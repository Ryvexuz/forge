#![allow(dead_code)]
//! Shared bridge helpers: name and output-directory validation, atomic writes,
//! staged all-or-nothing directory publishing with rollback, JSON strings via
//! `foundation::json`, and a small RGBA plot canvas.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use foundation::json::{self, JsonValue};

/// Default maximum byte length for validated bridge names.
pub const MAX_NAME_LEN: usize = 64;

/// Maximum byte length allowed for individual path segments inside `resolve_child_path`.
const MAX_PATH_SEGMENT_LEN: usize = 255;

/// Upper bound on temp-name collision retries during atomic write creation.
const MAX_TEMP_ATTEMPTS: usize = 32;

/// Upper bound on staging-directory collision retries during staged publishing.
const MAX_STAGING_DIR_ATTEMPTS: usize = 64;

/// Upper bound on staging-directory cleanup retries on transient I/O errors.
const MAX_STAGING_CLEANUP_ATTEMPTS: usize = 3;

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
/// (`CON`, `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, `COM0`..`COM9`,
/// `LPT0`..`LPT9`, `COM¹`..`COM³`, `LPT¹`..`LPT³`), case-insensitively,
/// including forms with extensions (such as `CON.txt`) or trailing
/// dots/spaces (such as `NUL. ` or `com1 .json`).
#[must_use]
pub fn is_windows_reserved_name(name: &str) -> bool {
    let trimmed = name.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return false;
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix)
            && matches!(
                rest,
                "0" | "1"
                    | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "\u{b9}"
                    | "\u{b2}"
                    | "\u{b3}"
            )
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
/// - path separators (`/`, `\`) and Windows-forbidden characters (`<>:"|?*`),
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
    if name.chars().any(|c| "<>:\"|?*".contains(c)) {
        return Err(BridgeSupportError::InvalidName(format!(
            "{name:?} must not contain Windows-forbidden characters (<>:\"|?*)"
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

/// Validates a relative child path into normalized path segments without
/// touching the filesystem.
fn validate_relative_child_segments(relative_child: &Path) -> BridgeSupportResult<Vec<&str>> {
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
    if raw_child.contains('\\') {
        return Err(BridgeSupportError::InvalidPath(format!(
            "child path {} must not contain backslashes",
            relative_child.display()
        )));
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
            "child path {} must refer to a non-empty relative path",
            relative_child.display()
        )));
    }
    Ok(segments)
}

/// Resolves a relative child path strictly inside a validated `base_dir`.
///
/// Rejects absolute paths, `..` traversal, empty/`.`-only relative paths,
/// unsafe segment names (including Windows reserved names and backslashes),
/// and any existing symlink along the resolved prefix.
pub fn resolve_child_path(base_dir: &Path, relative_child: &Path) -> BridgeSupportResult<PathBuf> {
    let norm_base = validate_output_dir(base_dir)?;
    let segments = validate_relative_child_segments(relative_child)?;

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
// 3b. Staged all-or-nothing directory publish with rollback
// ---------------------------------------------------------------------------

trait PublishHook {
    fn on_create_parent_dir(&mut self, _path: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
    fn on_create_staging_dir(&mut self, _path: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
    fn on_write_staged_file(&mut self, _index: usize, _rel_path: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
    fn on_sync_staged_file(&mut self, _index: usize, _rel_path: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
    fn on_rename_fresh_target(&mut self, _target: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
    fn on_create_backup_dir(&mut self, _backup_dir: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
    fn on_create_target_subdir(&mut self, _subdir: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
    fn on_backup_target(&mut self, _index: usize, _rel_path: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
    fn on_swap_target(&mut self, _index: usize, _rel_path: &Path) -> BridgeSupportResult<()> {
        Ok(())
    }
}

struct NoopPublishHook;
impl PublishHook for NoopPublishHook {}

struct StagingDirGuard {
    path: PathBuf,
    active: Cell<bool>,
}

impl StagingDirGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            active: Cell::new(true),
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&self) {
        self.active.set(false);
    }

    fn cleanup_now(&self) -> Result<(), io::Error> {
        if !self.active.replace(false) {
            return Ok(());
        }
        let mut last_err = None;
        for attempt in 0..MAX_STAGING_CLEANUP_ATTEMPTS {
            match fs::remove_dir_all(&self.path) {
                Ok(()) => return Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(err) => {
                    last_err = Some(err);
                    if attempt + 1 < MAX_STAGING_CLEANUP_ATTEMPTS {
                        std::thread::sleep(Duration::from_millis(5 * (attempt as u64 + 1)));
                    }
                }
            }
        }
        Err(last_err.expect("cleanup loop ran at least once"))
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        let _ = self.cleanup_now();
    }
}

struct CreatedDirsGuard {
    dirs: Vec<PathBuf>,
    active: bool,
}

impl CreatedDirsGuard {
    fn new() -> Self {
        Self {
            dirs: Vec::new(),
            active: true,
        }
    }

    fn push(&mut self, dir: PathBuf) {
        self.dirs.push(dir);
    }

    fn disarm(&mut self) {
        self.active = false;
    }

    fn rollback_now(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        if self.active {
            for dir in self.dirs.iter().rev() {
                if let Err(err) = fs::remove_dir(dir)
                    && err.kind() != io::ErrorKind::NotFound
                {
                    errors.push(format!("remove created dir {}: {err}", dir.display()));
                }
            }
            self.active = false;
        }
        errors
    }
}

impl Drop for CreatedDirsGuard {
    fn drop(&mut self) {
        let _ = self.rollback_now();
    }
}

struct SwappedFile<'a> {
    target_path: PathBuf,
    backup_path: PathBuf,
    had_previous: bool,
    installed: Option<&'a [u8]>,
}

impl SwappedFile<'_> {
    // Never restore over a file that appeared after the backup, or unlink
    // someone else's edits to an installed file. Compare on rollback only.
    fn undo(&self) -> BridgeSupportResult<()> {
        use std::io::Read;
        if !self.had_previous && self.installed.is_none() {
            return Ok(());
        }
        check_existing_dir_prefixes(self.target_path.parent().expect("target parent"))?;
        let current = symlink_metadata_checked(&self.target_path)?;
        if let Some(meta) = &current {
            let changed = || BridgeSupportError::Io("target occupied or edited".into());
            let expected = self.installed.ok_or_else(changed)?;
            if !meta.is_file() || meta.len() != expected.len() as u64 {
                return Err(changed());
            }
            let mut file =
                File::open(&self.target_path).map_err(|e| BridgeSupportError::Io(e.to_string()))?;
            let mut buf = [0u8; 8192];
            for part in expected.chunks(buf.len()) {
                let block = &mut buf[..part.len()];
                file.read_exact(block)
                    .map_err(|e| BridgeSupportError::Io(e.to_string()))?;
                if block != part {
                    return Err(changed());
                }
            }
        }
        if self.had_previous {
            check_existing_dir_prefixes(self.backup_path.parent().expect("backup parent"))?;
            if !symlink_metadata_checked(&self.backup_path)?.is_some_and(|m| m.is_file()) {
                return Err(BridgeSupportError::Io(
                    "backup missing or not a regular file".into(),
                ));
            }
            // Never delete an install as a fallback for a failed rename.
            fs::rename(&self.backup_path, &self.target_path)
                .map_err(|e| BridgeSupportError::Io(e.to_string()))?;
        } else if current.is_some() {
            fs::remove_file(&self.target_path)
                .map_err(|e| BridgeSupportError::Io(e.to_string()))?;
        }
        Ok(())
    }
}

struct RollbackOutcome {
    errors: Vec<String>,
    preserved_backups: Vec<PathBuf>,
}

struct SwapRollbackGuard<'a> {
    entries: Vec<SwappedFile<'a>>,
    staging_guard: &'a StagingDirGuard,
    active: bool,
}

impl<'a> SwapRollbackGuard<'a> {
    fn new(capacity: usize, staging_guard: &'a StagingDirGuard) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            staging_guard,
            active: true,
        }
    }

    fn push(&mut self, entry: SwappedFile<'a>) {
        self.entries.push(entry);
    }

    fn mark_last_installed(&mut self, bytes: &'a [u8]) {
        if let Some(last) = self.entries.last_mut() {
            last.installed = Some(bytes);
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }

    fn rollback_now(&mut self) -> RollbackOutcome {
        let mut outcome = RollbackOutcome {
            errors: Vec::new(),
            preserved_backups: Vec::new(),
        };
        if !self.active {
            return outcome;
        }
        for entry in self.entries.iter().rev() {
            if let Err(err) = entry.undo() {
                if entry.had_previous {
                    self.staging_guard.disarm();
                    outcome.preserved_backups.push(entry.backup_path.clone());
                    outcome.errors.push(format!(
                        "restore {} from {} (backup preserved): {err}",
                        entry.target_path.display(),
                        entry.backup_path.display()
                    ));
                } else {
                    outcome.errors.push(format!(
                        "remove newly installed {}: {err}",
                        entry.target_path.display()
                    ));
                }
            }
        }
        self.active = false;
        outcome
    }
}

impl Drop for SwapRollbackGuard<'_> {
    fn drop(&mut self) {
        for detail in self.rollback_now().errors {
            let _ = writeln!(io::stderr(), "bridge rollback: {detail}");
        }
    }
}

struct NormalizedPublishEntry<'a> {
    rel_path: PathBuf,
    bytes: &'a [u8],
}

fn normalize_publish_entries<'a, P, B>(
    files: &'a [(P, B)],
) -> BridgeSupportResult<Vec<NormalizedPublishEntry<'a>>>
where
    P: AsRef<Path>,
    B: AsRef<[u8]>,
{
    let mut entries = Vec::with_capacity(files.len());
    let mut file_paths = BTreeSet::new();
    let mut dir_prefixes = BTreeSet::new();

    for (raw_path, bytes) in files {
        let segments = validate_relative_child_segments(raw_path.as_ref())?;
        let mut rel_path = PathBuf::new();
        let last_idx = segments.len() - 1;
        for (idx, seg) in segments.iter().enumerate() {
            rel_path.push(seg);
            if idx < last_idx {
                if file_paths.contains(&rel_path) {
                    return Err(BridgeSupportError::InvalidPath(format!(
                        "publish path conflict: {} is both a file and a directory prefix",
                        rel_path.display()
                    )));
                }
                dir_prefixes.insert(rel_path.clone());
            }
        }
        if !file_paths.insert(rel_path.clone()) {
            return Err(BridgeSupportError::InvalidArgument(format!(
                "duplicate publish path {}",
                rel_path.display()
            )));
        }
        if dir_prefixes.contains(&rel_path) {
            return Err(BridgeSupportError::InvalidPath(format!(
                "publish path conflict: {} is both a file and a directory prefix",
                rel_path.display()
            )));
        }
        entries.push(NormalizedPublishEntry {
            rel_path,
            bytes: bytes.as_ref(),
        });
    }

    Ok(entries)
}

fn validate_existing_target_entries(
    norm_target: &Path,
    entries: &[NormalizedPublishEntry<'_>],
) -> BridgeSupportResult<()> {
    for entry in entries {
        let mut cur = norm_target.to_path_buf();
        let components: Vec<_> = entry.rel_path.components().collect();
        let last_idx = components.len() - 1;
        for (idx, comp) in components.into_iter().enumerate() {
            cur.push(comp);
            if let Some(meta) = symlink_metadata_checked(&cur)? {
                if idx < last_idx {
                    if !meta.is_dir() {
                        return Err(BridgeSupportError::InvalidPath(format!(
                            "intermediate path {} exists and is not a directory",
                            cur.display()
                        )));
                    }
                } else if !meta.is_file() {
                    return Err(BridgeSupportError::InvalidPath(format!(
                        "target {} exists and is not a regular file",
                        cur.display()
                    )));
                }
            } else {
                break;
            }
        }
    }
    Ok(())
}

fn ensure_dir_tracking_created<H: PublishHook>(
    dir: &Path,
    created: &mut CreatedDirsGuard,
    hook: &mut H,
    is_parent: bool,
) -> BridgeSupportResult<()> {
    let mut prefix = PathBuf::new();
    for comp in dir.components() {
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
                if is_parent {
                    hook.on_create_parent_dir(&prefix)?;
                } else {
                    hook.on_create_target_subdir(&prefix)?;
                }
                match fs::create_dir(&prefix) {
                    Ok(()) => created.push(prefix.clone()),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => {
                        return Err(BridgeSupportError::Io(format!(
                            "create directory {}: {err}",
                            prefix.display()
                        )));
                    }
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
    Ok(())
}

fn create_unique_staging_dir<H: PublishHook>(
    parent: &Path,
    label: &str,
    hook: &mut H,
) -> BridgeSupportResult<PathBuf> {
    let clean_label: String = label.trim_start_matches('.').chars().take(32).collect();
    let stem = if clean_label.is_empty() {
        "bridge"
    } else {
        clean_label.as_str()
    };
    let pid = std::process::id();

    for _ in 0..MAX_STAGING_DIR_ATTEMPTS {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{stem}.publish-{pid}-{seq}.tmp"));
        hook.on_create_staging_dir(&candidate)?;
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(BridgeSupportError::Io(format!(
                    "create staging directory {}: {err}",
                    candidate.display()
                )));
            }
        }
    }

    Err(BridgeSupportError::Io(format!(
        "failed to create unique staging directory in {} after {MAX_STAGING_DIR_ATTEMPTS} attempts",
        parent.display()
    )))
}

fn stage_entries<H: PublishHook>(
    stage_root: &Path,
    entries: &[NormalizedPublishEntry<'_>],
    hook: &mut H,
) -> BridgeSupportResult<()> {
    for (index, entry) in entries.iter().enumerate() {
        let staged_path = stage_root.join(&entry.rel_path);
        if let Some(parent) = staged_path.parent()
            && parent != stage_root
        {
            fs::create_dir_all(parent).map_err(|err| {
                BridgeSupportError::Io(format!(
                    "create staged subdirectory {}: {err}",
                    parent.display()
                ))
            })?;
        }
        hook.on_write_staged_file(index, &entry.rel_path)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged_path)
            .map_err(|err| {
                BridgeSupportError::Io(format!(
                    "create staged file {}: {err}",
                    staged_path.display()
                ))
            })?;
        file.write_all(entry.bytes).map_err(|err| {
            BridgeSupportError::Io(format!(
                "write staged file {}: {err}",
                staged_path.display()
            ))
        })?;
        hook.on_sync_staged_file(index, &entry.rel_path)?;
        file.sync_all().map_err(|err| {
            BridgeSupportError::Io(format!("sync staged file {}: {err}", staged_path.display()))
        })?;
    }
    Ok(())
}

fn attach_rollback_errors(
    err: BridgeSupportError,
    rollback_errors: &[String],
) -> BridgeSupportError {
    if rollback_errors.is_empty() {
        return err;
    }
    let joined = rollback_errors.join("; ");
    match err {
        BridgeSupportError::Io(msg) => {
            BridgeSupportError::Io(format!("{msg} (rollback errors: {joined})"))
        }
        other => BridgeSupportError::Io(format!("{other} (rollback errors: {joined})")),
    }
}

/// Failure before commitment. A retained outcome requires manual inspection.
/// Backup paths are provided as paths, regardless of how the error is displayed.
#[derive(Debug)]
pub(crate) enum PublishFailure {
    Rejected(BridgeSupportError),
    Restored(BridgeSupportError),
    Retained {
        error: BridgeSupportError,
        backups: Vec<PathBuf>,
    },
}

impl From<BridgeSupportError> for PublishFailure {
    fn from(error: BridgeSupportError) -> Self {
        Self::Rejected(error)
    }
}

/// Published bytes are authoritative even if staging cleanup failed.
#[derive(Debug)]
pub(crate) struct CommittedPublication {
    pub(crate) target: PathBuf,
    pub(crate) cleanup_warning: Option<BridgeSupportError>,
}

pub(crate) type PublishOutcome = Result<CommittedPublication, PublishFailure>;

fn legacy_publish_result(outcome: PublishOutcome) -> BridgeSupportResult<PathBuf> {
    match outcome {
        Ok(CommittedPublication {
            target,
            cleanup_warning: None,
        }) => Ok(target),
        Ok(CommittedPublication {
            cleanup_warning: Some(error),
            ..
        })
        | Err(
            PublishFailure::Rejected(error)
            | PublishFailure::Restored(error)
            | PublishFailure::Retained { error, .. },
        ) => Err(error),
    }
}

fn publish_staged_dir_impl<P, B, H>(
    target_dir: &Path,
    files: &[(P, B)],
    hook: &mut H,
    adopt: impl FnOnce(&Path),
) -> PublishOutcome
where
    P: AsRef<Path>,
    B: AsRef<[u8]>,
    H: PublishHook,
{
    let norm_target = validate_output_dir(target_dir)?;
    let entries = normalize_publish_entries(files)?;

    let target_exists = match symlink_metadata_checked(&norm_target)? {
        Some(meta) => {
            if !meta.is_dir() {
                return Err(BridgeSupportError::InvalidPath(format!(
                    "{} exists and is not a directory",
                    norm_target.display()
                ))
                .into());
            }
            validate_existing_target_entries(&norm_target, &entries)?;
            true
        }
        None => false,
    };

    if !target_exists {
        let leaf_name = norm_target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                BridgeSupportError::InvalidPath(format!(
                    "target directory {} must have a valid UTF-8 leaf name",
                    norm_target.display()
                ))
            })?;
        let parent = match norm_target.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };

        let mut created_parents = CreatedDirsGuard::new();
        ensure_dir_tracking_created(parent, &mut created_parents, hook, true)?;

        let staging = create_unique_staging_dir(parent, leaf_name, hook)?;
        let staging_guard = StagingDirGuard::new(staging);

        stage_entries(staging_guard.path(), &entries, hook)?;

        hook.on_rename_fresh_target(&norm_target)?;
        // Best-effort check against a target appearing during staging. This
        // check and `fs::rename` below are separate operations (and POSIX
        // `rename` can replace an empty directory); concurrent writers to
        // `target_dir` are not supported.
        if symlink_metadata_checked(&norm_target)?.is_some() {
            return Err(BridgeSupportError::Io(format!(
                "target directory {} appeared concurrently during staging",
                norm_target.display()
            ))
            .into());
        }

        foundation::path::rename_folder(staging_guard.path(), &norm_target).map_err(|err| {
            BridgeSupportError::Io(format!(
                "rename staged directory {} -> {}: {err}",
                staging_guard.path().display(),
                norm_target.display()
            ))
        })?;
        staging_guard.disarm();
        created_parents.disarm();
        adopt(&norm_target);
        return Ok(CommittedPublication {
            target: norm_target,
            cleanup_warning: None,
        });
    }

    if entries.is_empty() {
        adopt(&norm_target);
        return Ok(CommittedPublication {
            target: norm_target,
            cleanup_warning: None,
        });
    }

    // Existing target: stage inside `norm_target` so renames are guaranteed
    // same-filesystem and work even when `norm_target`'s parent is read-only.
    // Drop order guarantees rollback runs in reverse: swaps -> created subdirs -> staging dir.
    // `swap_guard` holds a shared reference to `staging_guard` so any failed
    // backup restore disarms `staging_guard` on both explicit rollback and
    // drop/unwind paths, keeping `<staging>/backup` intact.
    let staging = create_unique_staging_dir(&norm_target, "bridge", hook)?;
    let staging_guard = StagingDirGuard::new(staging);

    let payload_dir = staging_guard.path().join("payload");
    fs::create_dir(&payload_dir).map_err(|err| {
        BridgeSupportError::Io(format!(
            "create staging payload directory {}: {err}",
            payload_dir.display()
        ))
    })?;
    stage_entries(&payload_dir, &entries, hook)?;

    let backup_dir = staging_guard.path().join("backup");
    hook.on_create_backup_dir(&backup_dir)?;
    fs::create_dir(&backup_dir).map_err(|err| {
        BridgeSupportError::Io(format!(
            "create staging backup directory {}: {err}",
            backup_dir.display()
        ))
    })?;

    let mut created_subdirs = CreatedDirsGuard::new();
    for entry in &entries {
        if let Some(rel_parent) = entry.rel_path.parent()
            && !rel_parent.as_os_str().is_empty()
        {
            let target_subdir = norm_target.join(rel_parent);
            ensure_dir_tracking_created(&target_subdir, &mut created_subdirs, hook, false)?;
        }
    }

    let mut swap_guard = SwapRollbackGuard::new(entries.len(), &staging_guard);
    let mut failure: Option<BridgeSupportError> = None;

    // Concurrent writers to `norm_target` are not supported: metadata/symlink
    // checks and the backup/install `fs::rename` calls below are separate
    // steps, so an external writer mutating `norm_target` concurrently can
    // race with individual file swaps.
    for (index, entry) in entries.iter().enumerate() {
        let target_path = norm_target.join(&entry.rel_path);
        let staged_path = payload_dir.join(&entry.rel_path);
        let backup_path = backup_dir.join(&entry.rel_path);

        if let Err(err) = hook.on_backup_target(index, &entry.rel_path) {
            failure = Some(err);
            break;
        }

        if let Err(err) =
            validate_existing_target_entries(&norm_target, std::slice::from_ref(entry))
        {
            failure = Some(err);
            break;
        }

        let had_previous = match symlink_metadata_checked(&target_path) {
            Ok(Some(meta)) if !meta.is_file() => {
                failure = Some(BridgeSupportError::InvalidPath(format!(
                    "target {} exists and is not a regular file",
                    target_path.display()
                )));
                break;
            }
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(err) => {
                failure = Some(err);
                break;
            }
        };

        if had_previous {
            if let Some(backup_parent) = backup_path.parent()
                && backup_parent != backup_dir
                && let Err(err) = fs::create_dir_all(backup_parent)
            {
                failure = Some(BridgeSupportError::Io(format!(
                    "create backup subdirectory {}: {err}",
                    backup_parent.display()
                )));
                break;
            }
            if let Err(err) = fs::rename(&target_path, &backup_path) {
                failure = Some(BridgeSupportError::Io(format!(
                    "backup existing target {} -> {}: {err}",
                    target_path.display(),
                    backup_path.display()
                )));
                break;
            }
        }

        swap_guard.push(SwappedFile {
            target_path: target_path.clone(),
            backup_path,
            had_previous,
            installed: None,
        });

        if let Err(err) = hook.on_swap_target(index, &entry.rel_path) {
            failure = Some(err);
            break;
        }

        // Detect a new occupant after backup, before attempting the install.
        let vacant = check_existing_dir_prefixes(target_path.parent().expect("target parent"))
            .and_then(|()| symlink_metadata_checked(&target_path));
        match vacant {
            Ok(None) => {}
            Ok(Some(_)) => {
                failure = Some(BridgeSupportError::Io(format!(
                    "target {} appeared during publication",
                    target_path.display()
                )));
                break;
            }
            Err(err) => {
                failure = Some(err);
                break;
            }
        }

        if let Err(err) = fs::rename(&staged_path, &target_path) {
            failure = Some(BridgeSupportError::Io(format!(
                "install staged file {} -> {}: {err}",
                staged_path.display(),
                target_path.display()
            )));
            break;
        }
        swap_guard.mark_last_installed(entry.bytes);
    }

    if let Some(err) = failure {
        let changed_files = swap_guard
            .entries
            .iter()
            .any(|entry| entry.had_previous || entry.installed.is_some());
        let rollback = swap_guard.rollback_now();
        let mut rollback_errors = rollback.errors;
        rollback_errors.extend(created_subdirs.rollback_now());
        if rollback.preserved_backups.is_empty() {
            if let Err(cleanup_err) = staging_guard.cleanup_now() {
                rollback_errors.push(format!(
                    "remove staging directory {}: {cleanup_err}",
                    staging_guard.path().display()
                ));
            }
        } else {
            // `swap_guard.rollback_now()` already disarmed `staging_guard` so
            // the un-restored backups survive on disk.
            rollback_errors.push(format!(
                "staging directory {} preserved to protect un-restored backups",
                staging_guard.path().display()
            ));
        }
        let error = attach_rollback_errors(err, &rollback_errors);
        return Err(if !rollback_errors.is_empty() {
            PublishFailure::Retained {
                error,
                backups: rollback.preserved_backups,
            }
        } else if changed_files {
            PublishFailure::Restored(error)
        } else {
            PublishFailure::Rejected(error)
        });
    }

    swap_guard.disarm();
    created_subdirs.disarm();
    adopt(&norm_target);
    let cleanup_warning = staging_guard.cleanup_now().err().map(|err| {
        BridgeSupportError::Io(format!(
            "published files to {}, but failed to remove staging directory {}: {err}",
            norm_target.display(),
            staging_guard.path().display()
        ))
    });
    Ok(CommittedPublication {
        target: norm_target,
        cleanup_warning,
    })
}

/// Call the infallible adoption step once the output is committed, before
/// cleanup. Consumers should prepare their replacement DB before publishing
/// and only move it into place here. A cleanup warning is a committed result.
pub(crate) fn publish_staged_dir_with_commit<P, B>(
    target_dir: &Path,
    files: &[(P, B)],
    adopt: impl FnOnce(&Path),
) -> PublishOutcome
where
    P: AsRef<Path>,
    B: AsRef<[u8]>,
{
    publish_staged_dir_impl(target_dir, files, &mut NoopPublishHook, adopt)
}

/// Publishes `files` into `target_dir` using a private staging directory and
/// rollback on failure.
///
/// Every `(relative_path, bytes)` entry is validated strictly inside
/// `target_dir`, rejecting empty or absolute paths, `..`, backslashes, control
/// characters, unsafe or Windows-reserved segment names, duplicate paths, and
/// file/directory prefix collisions. Symlinks on `target_dir` or any existing
/// prefix/target, as well as existing non-directory prefixes or non-regular
/// target files, are refused before mutating the target folder.
///
/// - When `target_dir` does not yet exist, missing parent directories are
///   created safely (and removed on rollback), all files are written and synced
///   into a unique sibling staging directory, and the staging directory is
///   renamed into `target_dir` in one step.
/// - When `target_dir` already exists, all files are written and synced into a
///   unique staging directory inside `target_dir`, each existing target file is
///   moved to a private backup directory, and each staged file is swapped in by
///   rename. On failure (or unwind), rollback attempts to restore every
///   previously swapped file from backup, remove newly installed files and
///   newly created subdirectories, and delete the staging directory.
///
/// # Limitations and failure semantics
///
/// - **Failed rollback restore**: if restoring any backed-up file fails,
///   rollback still attempts the remaining restores, keeps the staging
///   directory intact (on both error-return and drop/unwind paths) so original
///   bytes are not lost, and reports the preserved backup and staging paths in
///   the returned error.
/// - **Abrupt termination mid-swap**: on an existing `target_dir`, the
///   per-file backup-and-swap loop is not crash-atomic across multiple files.
///   If the process is killed or power is lost mid-swap, `target_dir` may hold
///   a mix of old and new files while backups of replaced files remain inside
///   `.bridge.publish-*.tmp/backup` for manual recovery.
/// - **Concurrent writers are not supported**: pre-rename metadata/symlink
///   checks and `std::fs::rename` are separate filesystem operations (POSIX
///   `rename` can also replace an empty directory on fresh publish or a file
///   appearing between backup and swap). Callers must serialize publishes to
///   the same `target_dir` and avoid concurrent mutations to it.
/// - **Staging cleanup failure after swap**: once all files are swapped into an
///   existing `target_dir`, removing the staging directory is retried briefly;
///   if removal still fails, a [`BridgeSupportError::Io`] naming the leftover
///   staging directory is returned while the published files remain in place.
///
/// Returns the lexically normalized `target_dir` path on success.
pub fn publish_staged_dir<P, B>(target_dir: &Path, files: &[(P, B)]) -> BridgeSupportResult<PathBuf>
where
    P: AsRef<Path>,
    B: AsRef<[u8]>,
{
    legacy_publish_result(publish_staged_dir_with_commit(target_dir, files, |_| {}))
}

/// Checkpoints immediately before a staging or publication operation. A
/// failed check takes the same rollback path as a filesystem error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PublishStep {
    CreateParentDir(PathBuf),
    CreateStagingDir(PathBuf),
    WriteStagedFile { index: usize, rel_path: PathBuf },
    SyncStagedFile { index: usize, rel_path: PathBuf },
    RenameFreshTarget(PathBuf),
    CreateBackupDir(PathBuf),
    CreateTargetSubdir(PathBuf),
    BackupTarget { index: usize, rel_path: PathBuf },
    SwapTarget { index: usize, rel_path: PathBuf },
}

struct FnPublishHook<F>(F);

impl<F> PublishHook for FnPublishHook<F>
where
    F: FnMut(PublishStep) -> BridgeSupportResult<()>,
{
    fn on_create_parent_dir(&mut self, path: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::CreateParentDir(path.to_path_buf()))
    }
    fn on_create_staging_dir(&mut self, path: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::CreateStagingDir(path.to_path_buf()))
    }
    fn on_write_staged_file(&mut self, index: usize, rel_path: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::WriteStagedFile {
            index,
            rel_path: rel_path.to_path_buf(),
        })
    }
    fn on_sync_staged_file(&mut self, index: usize, rel_path: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::SyncStagedFile {
            index,
            rel_path: rel_path.to_path_buf(),
        })
    }
    fn on_rename_fresh_target(&mut self, target: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::RenameFreshTarget(target.to_path_buf()))
    }
    fn on_create_backup_dir(&mut self, backup_dir: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::CreateBackupDir(backup_dir.to_path_buf()))
    }
    fn on_create_target_subdir(&mut self, subdir: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::CreateTargetSubdir(subdir.to_path_buf()))
    }
    fn on_backup_target(&mut self, index: usize, rel_path: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::BackupTarget {
            index,
            rel_path: rel_path.to_path_buf(),
        })
    }
    fn on_swap_target(&mut self, index: usize, rel_path: &Path) -> BridgeSupportResult<()> {
        (self.0)(PublishStep::SwapTarget {
            index,
            rel_path: rel_path.to_path_buf(),
        })
    }
}

#[cfg(test)]
pub(crate) fn publish_staged_dir_with_hook<P, B, F>(
    target_dir: &Path,
    files: &[(P, B)],
    on_step: F,
) -> BridgeSupportResult<PathBuf>
where
    P: AsRef<Path>,
    B: AsRef<[u8]>,
    F: FnMut(PublishStep) -> BridgeSupportResult<()>,
{
    legacy_publish_result(publish_with_commit_hook(target_dir, files, on_step, |_| {}))
}

/// Like `publish_staged_dir_with_commit`, with a chance to check cancellation
/// and the caller's approved destination before each irreversible step.
pub(crate) fn publish_with_commit_hook<P, B, F>(
    target_dir: &Path,
    files: &[(P, B)],
    on_step: F,
    adopt: impl FnOnce(&Path),
) -> PublishOutcome
where
    P: AsRef<Path>,
    B: AsRef<[u8]>,
    F: FnMut(PublishStep) -> BridgeSupportResult<()>,
{
    publish_staged_dir_impl(target_dir, files, &mut FnPublishHook(on_step), adopt)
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
            (x_min, x_max) = expand_flat_axis(x_min);
        }
        if y_min == y_max {
            (y_min, y_max) = expand_flat_axis(y_min);
        }
        Some(Self {
            x_min,
            x_max,
            y_min,
            y_max,
        })
    }
}

fn expand_flat_axis(val: f64) -> (f64, f64) {
    let min = val - 0.5;
    let max = val + 0.5;
    if min.is_finite() && max.is_finite() && max > min {
        return (min, max);
    }
    let pad = (val.abs() * 0.5).max(0.5);
    let min = val - pad;
    let max = val + pad;
    if min.is_finite() && max.is_finite() && max > min {
        return (min, max);
    }
    // Near f64::MAX / -f64::MAX, step inward toward zero instead of overflowing.
    if val >= 0.0 {
        (val * 0.5, val)
    } else {
        (val, val * 0.5)
    }
}

const OUT_LEFT: u8 = 1;
const OUT_RIGHT: u8 = 2;
const OUT_BOTTOM: u8 = 4;
const OUT_TOP: u8 = 8;

fn outcode(x: f64, y: f64, left: f64, bottom: f64, right: f64, top: f64) -> u8 {
    let mut code = 0u8;
    if x < left {
        code |= OUT_LEFT;
    } else if x > right {
        code |= OUT_RIGHT;
    }
    if y < bottom {
        code |= OUT_BOTTOM;
    } else if y > top {
        code |= OUT_TOP;
    }
    code
}

/// Clips segment `(x0, y0) -> (x1, y1)` to `[left, right] x [bottom, top]`
/// using Cohen-Sutherland clipping in `f64` space.
#[allow(clippy::too_many_arguments)]
fn clip_segment_to_rect(
    mut x0: f64,
    mut y0: f64,
    mut x1: f64,
    mut y1: f64,
    left: f64,
    bottom: f64,
    right: f64,
    top: f64,
) -> Option<(f64, f64, f64, f64)> {
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return None;
    }
    let mut code0 = outcode(x0, y0, left, bottom, right, top);
    let mut code1 = outcode(x1, y1, left, bottom, right, top);

    for _ in 0..8 {
        if (code0 | code1) == 0 {
            return Some((x0, y0, x1, y1));
        }
        if (code0 & code1) != 0 {
            return None;
        }
        let dx = x1 - x0;
        let dy = y1 - y0;
        if !dx.is_finite() || !dy.is_finite() {
            return None;
        }

        let code_out = if code0 != 0 { code0 } else { code1 };
        let (x, y) = if (code_out & OUT_TOP) != 0 {
            if dy == 0.0 {
                return None;
            }
            (x0 + dx * ((top - y0) / dy), top)
        } else if (code_out & OUT_BOTTOM) != 0 {
            if dy == 0.0 {
                return None;
            }
            (x0 + dx * ((bottom - y0) / dy), bottom)
        } else if (code_out & OUT_RIGHT) != 0 {
            if dx == 0.0 {
                return None;
            }
            (right, y0 + dy * ((right - x0) / dx))
        } else {
            if dx == 0.0 {
                return None;
            }
            (left, y0 + dy * ((left - x0) / dx))
        };

        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if code_out == code0 {
            x0 = x;
            y0 = y;
            code0 = outcode(x0, y0, left, bottom, right, top);
        } else {
            x1 = x;
            y1 = y;
            code1 = outcode(x1, y1, left, bottom, right, top);
        }
    }
    None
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

    fn map_offset_f64(
        &self,
        x: f64,
        y: f64,
        bounds: PlotBounds,
        margin: i32,
    ) -> Option<(f64, f64)> {
        if !bounds.is_valid() || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let x_span = bounds.x_max - bounds.x_min;
        let y_span = bounds.y_max - bounds.y_min;
        if !x_span.is_finite() || !y_span.is_finite() || x_span <= 0.0 || y_span <= 0.0 {
            return None;
        }
        let (left, top, right, bottom) = self.plot_rect(margin);
        let span_x = (right - left) as f64;
        let span_y = (bottom - top) as f64;
        let ox = ((x - bounds.x_min) / x_span) * span_x;
        let oy = ((y - bounds.y_min) / y_span) * span_y;
        if !ox.is_finite() || !oy.is_finite() {
            return None;
        }
        Some((ox, oy))
    }

    fn map_clipped_point(
        &self,
        x: f64,
        y: f64,
        bounds: PlotBounds,
        margin: i32,
    ) -> Option<(i32, i32)> {
        let (ox, oy) = self.map_offset_f64(x, y, bounds, margin)?;
        let (left, top, right, bottom) = self.plot_rect(margin);
        let px = left.saturating_add(ox.round() as i32).clamp(left, right);
        let py = bottom.saturating_sub(oy.round() as i32).clamp(top, bottom);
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

    /// Draws a polyline connecting consecutive finite points mapped through `bounds`,
    /// clipping each segment to the plot rectangle.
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
        let mut prev: Option<(f64, f64)> = None;
        let mut run_len = 0usize;
        for &(x, y) in points {
            if x.is_finite() && y.is_finite() {
                if let Some((x0, y0)) = prev
                    && let Some((cx0, cy0, cx1, cy1)) = clip_segment_to_rect(
                        x0,
                        y0,
                        x,
                        y,
                        bounds.x_min,
                        bounds.y_min,
                        bounds.x_max,
                        bounds.y_max,
                    )
                    && let (Some((px0, py0)), Some((px1, py1))) = (
                        self.map_clipped_point(cx0, cy0, bounds, margin),
                        self.map_clipped_point(cx1, cy1, bounds, margin),
                    )
                {
                    self.draw_line(px0, py0, px1, py1, color);
                }
                prev = Some((x, y));
                run_len += 1;
            } else {
                if run_len == 1
                    && let Some((px, py)) = prev
                    && px >= bounds.x_min
                    && px <= bounds.x_max
                    && py >= bounds.y_min
                    && py <= bounds.y_max
                    && let Some((ix, iy)) = self.map_clipped_point(px, py, bounds, margin)
                {
                    self.set_pixel(ix, iy, color);
                }
                prev = None;
                run_len = 0;
            }
        }
        if run_len == 1
            && let Some((px, py)) = prev
            && px >= bounds.x_min
            && px <= bounds.x_max
            && py >= bounds.y_min
            && py <= bounds.y_max
            && let Some((ix, iy)) = self.map_clipped_point(px, py, bounds, margin)
        {
            self.set_pixel(ix, iy, color);
        }
    }

    /// Draws filled square point markers of half-size `radius` at each finite point,
    /// skipping markers that fall completely outside the canvas.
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
        let rf = f64::from(r);
        let w = f64::from(self.width);
        let h = f64::from(self.height);
        let min_x = -rf;
        let min_y = -rf;
        let max_x = f64::from(self.width.saturating_sub(1)) + rf;
        let max_y = f64::from(self.height.saturating_sub(1)) + rf;
        let (left, _, _, bottom) = self.plot_rect(margin);
        let left_f = f64::from(left);
        let bottom_f = f64::from(bottom);
        for &(x, y) in points {
            if let Some((ox, oy)) = self.map_offset_f64(x, y, bounds, margin) {
                let px = left_f + ox.round();
                let py = bottom_f - oy.round();
                if px < min_x || px > max_x || py < min_y || py > max_y {
                    continue;
                }
                let x0 = (px - rf).clamp(0.0, w) as i32;
                let y0 = (py - rf).clamp(0.0, h) as i32;
                let x1 = (px + rf + 1.0).clamp(0.0, w) as i32;
                let y1 = (py + rf + 1.0).clamp(0.0, h) as i32;
                if x1 > x0 && y1 > y0 {
                    self.fill_rect(x0, y0, x1 - x0, y1 - y0, color);
                }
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
