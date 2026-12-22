//! Pending file and folder path request state (Wave 11).
//!
//! Backs the in-app typed path prompt for project save/open, deliverable
//! exports, and DEM/OBJ/GLB imports, including path normalization, parent
//! folder checks, read-only target protection, atomic writes, and explicit
//! overwrite confirmation.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const MAX_PATH_CHARS: usize = 1024;
const PROJECT_EXTENSION: &str = "bssession";

/// Kind of file path requested through the typed path prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathRequestKind {
    /// Save the active Studio project to a chosen `.bssession` path.
    ProjectSaveAs,
    /// Open an existing `.bssession` Studio project.
    ProjectOpen,
    /// Export the active CAD solid as STEP AP214 (`.step`).
    ExportCadStep,
    /// Export the active CAD solid as binary STL (`.stl`).
    ExportCadStl,
    /// Export the active CAD solid as RS-274 CNC G-code (`.nc`).
    ExportCadGcode,
    /// Export the active Geo DEM contour sheet as SVG (`.svg`).
    ExportGeoSvg,
    /// Export the active paint canvas as PNG (`.png`).
    ExportImagePng,
    /// Export the DCC hero character rig as binary glTF 2.0 (`.glb`).
    ExportDccHeroGlb,
    /// Export the authored terrain and entities as a `.bslevel` file.
    ExportPlayableLevel,
    /// Import a real GeoTIFF DEM heightfield (`.tif` / `.tiff`).
    ImportDem,
    /// Import a Wavefront `.obj` mesh into the Studio VisBuffer.
    ImportObj,
    /// Import a binary glTF 2.0 (`.glb`) mesh into the Studio VisBuffer.
    ImportGlb,
}

impl PathRequestKind {
    /// Returns `true` when this request writes a file to disk.
    #[must_use]
    pub const fn is_write(self) -> bool {
        matches!(
            self,
            Self::ProjectSaveAs
                | Self::ExportCadStep
                | Self::ExportCadStl
                | Self::ExportCadGcode
                | Self::ExportGeoSvg
                | Self::ExportImagePng
                | Self::ExportDccHeroGlb
                | Self::ExportPlayableLevel
        )
    }

    /// Returns `true` when this request reads an existing file from disk.
    #[must_use]
    pub const fn is_import(self) -> bool {
        !self.is_write()
    }

    /// Default extension appended when the typed path has no extension.
    ///
    /// Imports preserve the exact typed path so missing extensions are not
    /// silently rewritten.
    #[must_use]
    pub const fn default_extension(self) -> Option<&'static str> {
        match self {
            Self::ProjectSaveAs | Self::ProjectOpen => Some(PROJECT_EXTENSION),
            Self::ExportCadStep => Some("step"),
            Self::ExportCadStl => Some("stl"),
            Self::ExportCadGcode => Some("nc"),
            Self::ExportGeoSvg => Some("svg"),
            Self::ExportImagePng => Some("png"),
            Self::ExportDccHeroGlb => Some("glb"),
            Self::ExportPlayableLevel => Some("bslevel"),
            Self::ImportDem | Self::ImportObj | Self::ImportGlb => None,
        }
    }

    /// Modal title shown while editing the path.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::ProjectSaveAs => "Save project as",
            Self::ProjectOpen => "Open project",
            Self::ExportCadStep => "Export CAD STEP",
            Self::ExportCadStl => "Export CAD STL",
            Self::ExportCadGcode => "Export CAD G-code",
            Self::ExportGeoSvg => "Export Geo SVG",
            Self::ExportImagePng => "Export Image PNG",
            Self::ExportDccHeroGlb => "Export Hero GLB",
            Self::ExportPlayableLevel => "Export Level",
            Self::ImportDem => "Import GeoTIFF DEM",
            Self::ImportObj => "Import OBJ Mesh",
            Self::ImportGlb => "Import GLB Mesh",
        }
    }

    /// Banner header shown above the modal title.
    #[must_use]
    pub const fn category_header(self) -> &'static str {
        match self {
            Self::ProjectSaveAs | Self::ProjectOpen => "B R O A D S W O R D    /    P R O J E C T",
            Self::ImportDem | Self::ImportObj | Self::ImportGlb => {
                "B R O A D S W O R D    /    I M P O R T"
            }
            _ => "B R O A D S W O R D    /    E X P O R T",
        }
    }

    /// Short human-readable noun for error messages.
    #[must_use]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::ProjectSaveAs | Self::ProjectOpen => "project",
            Self::ExportCadStep => "STEP",
            Self::ExportCadStl => "STL",
            Self::ExportCadGcode => "G-code",
            Self::ExportGeoSvg => "SVG",
            Self::ExportImagePng => "PNG",
            Self::ExportDccHeroGlb => "GLB",
            Self::ExportPlayableLevel => "level",
            Self::ImportDem => "DEM",
            Self::ImportObj => "OBJ",
            Self::ImportGlb => "GLB",
        }
    }
}

/// Options controlling path request validation and folder handling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PathRequestOptions {
    /// When `true`, write requests create missing parent folders instead of
    /// returning a missing-parent error. Defaults to `false`.
    pub create_missing_parents: bool,
}

/// Current interaction phase of an active path request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathRequestPhase {
    /// User is entering or editing the path text.
    Editing,
    /// Target file already exists; explicit confirmation is required before
    /// overwriting.
    ConfirmOverwrite { target: PathBuf },
    /// Opening a project while edits are unsaved; explicit confirmation is
    /// required before discarding them.
    ConfirmDiscardUnsaved { target: PathBuf, unsaved: String },
}

/// State of the currently open path request modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePathRequest {
    pub kind: PathRequestKind,
    pub text: String,
    pub phase: PathRequestPhase,
    pub error: Option<String>,
    pub options: PathRequestOptions,
}

/// Record of the most recently completed path request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedPathRequest {
    pub kind: PathRequestKind,
    pub path: PathBuf,
    pub overwrote_existing: bool,
}

/// Result returned by submitting a path request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathRequestOutcome {
    /// The request completed against `path`.
    Completed {
        kind: PathRequestKind,
        path: PathBuf,
        overwrote_existing: bool,
    },
    /// Target exists; the prompt is now awaiting explicit overwrite confirmation.
    NeedsOverwriteConfirmation {
        kind: PathRequestKind,
        path: PathBuf,
    },
    /// Opening a project with unsaved changes; awaiting discard confirmation.
    NeedsDiscardConfirmation { path: PathBuf, unsaved: String },
}

/// Holds the active typed path prompt and most recent completed path request.
#[derive(Debug, Default, Clone)]
pub struct PathRequestState {
    active: Option<ActivePathRequest>,
    last_completed: Option<CompletedPathRequest>,
}

impl PathRequestState {
    /// Returns `true` while a typed path request or confirmation is open.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Returns the active path request, if any.
    #[must_use]
    pub fn active(&self) -> Option<&ActivePathRequest> {
        self.active.as_ref()
    }

    /// Returns the active request kind, if any.
    #[must_use]
    pub fn kind(&self) -> Option<PathRequestKind> {
        self.active.as_ref().map(|req| req.kind)
    }

    /// Returns the current typed path text, if any.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        self.active.as_ref().map(|req| req.text.as_str())
    }

    /// Returns the current prompt error message, if any.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.active.as_ref().and_then(|req| req.error.as_deref())
    }

    /// Returns the current interaction phase, if any.
    #[must_use]
    pub fn phase(&self) -> Option<&PathRequestPhase> {
        self.active.as_ref().map(|req| &req.phase)
    }

    /// Returns `true` when the active prompt is awaiting overwrite confirmation.
    #[must_use]
    pub fn is_confirming_overwrite(&self) -> bool {
        matches!(
            self.active.as_ref().map(|req| &req.phase),
            Some(PathRequestPhase::ConfirmOverwrite { .. })
        )
    }

    /// Returns the existing file path awaiting overwrite confirmation, if any.
    #[must_use]
    pub fn pending_overwrite(&self) -> Option<&Path> {
        match self.active.as_ref().map(|req| &req.phase) {
            Some(PathRequestPhase::ConfirmOverwrite { target }) => Some(target.as_path()),
            _ => None,
        }
    }

    /// Returns the most recently completed path request, if any.
    #[must_use]
    pub fn last_completed(&self) -> Option<&CompletedPathRequest> {
        self.last_completed.as_ref()
    }

    /// Returns the modal title for the active prompt.
    #[must_use]
    pub fn title(&self) -> Option<&'static str> {
        let req = self.active.as_ref()?;
        Some(match req.phase {
            PathRequestPhase::Editing => req.kind.title(),
            PathRequestPhase::ConfirmOverwrite { .. } => "Confirm overwrite",
            PathRequestPhase::ConfirmDiscardUnsaved { .. } => "Discard unsaved changes",
        })
    }

    /// Snapshot `(title, text, error)` matching `DesktopStudioApp::project_prompt`.
    #[must_use]
    pub fn prompt_snapshot(&self) -> Option<(&'static str, &str, Option<&str>)> {
        let req = self.active.as_ref()?;
        let title = self.title()?;
        Some((title, req.text.as_str(), req.error.as_deref()))
    }

    /// Opens a new path request with default options.
    pub fn open(&mut self, kind: PathRequestKind, initial_text: impl Into<String>) {
        self.open_with_options(kind, initial_text, PathRequestOptions::default());
    }

    /// Opens a new path request with explicit options.
    pub fn open_with_options(
        &mut self,
        kind: PathRequestKind,
        initial_text: impl Into<String>,
        options: PathRequestOptions,
    ) {
        self.active = Some(ActivePathRequest {
            kind,
            text: initial_text.into(),
            phase: PathRequestPhase::Editing,
            error: None,
            options,
        });
    }

    /// Updates `create_missing_parents` on the active request, if open.
    pub fn set_create_missing_parents(&mut self, create: bool) {
        if let Some(req) = self.active.as_mut() {
            req.options.create_missing_parents = create;
        }
    }

    /// Replaces the typed path text and returns to editing mode.
    pub fn set_text(&mut self, text: impl Into<String>) {
        if let Some(req) = self.active.as_mut() {
            req.text = text.into();
            req.phase = PathRequestPhase::Editing;
            req.error = None;
        }
    }

    /// Appends a character to the typed path text. Typing while awaiting
    /// overwrite confirmation returns to editing mode so the path can be changed.
    pub fn push_char(&mut self, ch: char) {
        let Some(req) = self.active.as_mut() else {
            return;
        };
        if ch.is_control() || req.text.chars().count() >= MAX_PATH_CHARS {
            return;
        }
        if matches!(
            req.phase,
            PathRequestPhase::Editing | PathRequestPhase::ConfirmOverwrite { .. }
        ) {
            req.phase = PathRequestPhase::Editing;
            req.text.push(ch);
            req.error = None;
        }
    }

    /// Removes the last character from the typed path text. Backspacing while
    /// awaiting overwrite confirmation returns to editing mode.
    pub fn pop_char(&mut self) {
        let Some(req) = self.active.as_mut() else {
            return;
        };
        if matches!(
            req.phase,
            PathRequestPhase::Editing | PathRequestPhase::ConfirmOverwrite { .. }
        ) {
            req.phase = PathRequestPhase::Editing;
            req.text.pop();
            req.error = None;
        }
    }

    /// Cancels and closes the active path request without modifying any file.
    pub fn cancel(&mut self) -> bool {
        self.active.take().is_some()
    }

    pub(crate) fn enter_overwrite_confirmation(&mut self, target: PathBuf) {
        if let Some(req) = self.active.as_mut() {
            let label = display_file_label(&target);
            req.error = Some(format!(
                "File exists ({label}) — refusing to overwrite without confirmation. Press Enter to overwrite or Esc to cancel."
            ));
            req.phase = PathRequestPhase::ConfirmOverwrite { target };
        }
    }

    pub(crate) fn enter_discard_confirmation(&mut self, target: PathBuf, unsaved: String) {
        if let Some(req) = self.active.as_mut() {
            req.error = None;
            req.phase = PathRequestPhase::ConfirmDiscardUnsaved { target, unsaved };
        }
    }

    pub(crate) fn fail_to_editing(&mut self, error: String) {
        if let Some(req) = self.active.as_mut() {
            req.phase = PathRequestPhase::Editing;
            req.error = Some(error);
        }
    }

    pub(crate) fn finish_completed(
        &mut self,
        kind: PathRequestKind,
        path: PathBuf,
        overwrote_existing: bool,
    ) {
        self.active = None;
        self.last_completed = Some(CompletedPathRequest {
            kind,
            path,
            overwrote_existing,
        });
    }
}

/// Short display name for status and confirmation messages.
pub(crate) fn display_file_label(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Normalizes a user-typed path string for `kind`.
///
/// Preserves spaces inside folder and file names, strips matching outer
/// single or double quotes, rejects empty/directory/NUL inputs, and appends
/// `kind.default_extension()` when no extension is present.
pub fn normalize_request_path(kind: PathRequestKind, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    let unquoted = if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    if unquoted.trim().is_empty() {
        return Err(
            if matches!(
                kind,
                PathRequestKind::ProjectSaveAs | PathRequestKind::ProjectOpen
            ) {
                "Type a project path".into()
            } else {
                "Type a file path".into()
            },
        );
    }
    if unquoted.contains('\0') {
        return Err("Path contains an invalid NUL character".into());
    }
    if unquoted.ends_with('/') || unquoted.ends_with('\\') {
        return Err("Type a file name, not a folder".into());
    }
    let mut path = PathBuf::from(unquoted);
    if path.file_name().is_none() {
        return Err("Type a file name, not a folder".into());
    }
    if let Some(ext) = kind.default_extension()
        && path.extension().is_none()
    {
        path.set_extension(ext);
    }
    Ok(path)
}

/// Validates that a read/import path refers to an existing regular file.
pub fn validate_read_target(kind: PathRequestKind, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if !parent.exists() {
            if kind == PathRequestKind::ProjectOpen {
                return Err(format!(
                    "No project file at {} (parent folder does not exist: {})",
                    path.display(),
                    parent.display()
                ));
            }
            return Err(format!(
                "Parent folder does not exist: {}",
                parent.display()
            ));
        }
        if !parent.is_dir() {
            return Err(format!("Parent path is not a folder: {}", parent.display()));
        }
    }
    if path.is_dir() {
        return Err(format!(
            "Path is a directory, not a file: {}",
            path.display()
        ));
    }
    if !path.is_file() {
        return Err(format!("No {} file at {}", kind.noun(), path.display()));
    }
    Ok(())
}

/// Validates that the parent folder of a write target is usable.
pub fn check_parent_folder(path: &Path, create_missing_parents: bool) -> Result<(), String> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    if parent.exists() {
        if !parent.is_dir() {
            return Err(format!("Parent path is not a folder: {}", parent.display()));
        }
        return Ok(());
    }
    for ancestor in parent.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        if ancestor.exists() {
            if !ancestor.is_dir() {
                return Err(format!(
                    "Parent path is not a folder: {}",
                    ancestor.display()
                ));
            }
            break;
        }
    }
    if create_missing_parents {
        Ok(())
    } else {
        Err(format!(
            "Parent folder does not exist: {}",
            parent.display()
        ))
    }
}

/// Checks whether a target file path already exists on disk (including symlinks).
#[must_use]
pub fn target_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Rejects directory targets and read-only files before any write is attempted.
pub fn check_writable_target(path: &Path) -> Result<(), String> {
    if path.file_name().is_none() {
        return Err("Type a file name, not a folder".into());
    }
    if let Ok(sym_meta) = fs::symlink_metadata(path) {
        if sym_meta.is_dir() {
            return Err(format!("Target path is a directory: {}", path.display()));
        }
        if let Ok(meta) = fs::metadata(path) {
            if meta.is_dir() {
                return Err(format!("Target path is a directory: {}", path.display()));
            }
            if meta.permissions().readonly() {
                return Err(format!("Target file is read-only: {}", path.display()));
            }
        }
    }
    Ok(())
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file.
///
/// When `allow_overwrite` is `true`, publishes by renaming the staging file
/// over `path`. When `allow_overwrite` is `false`, publishes with a no-replace
/// hard link so a file created concurrently is never silently overwritten.
///
/// Refuses directory targets and read-only files up front, respects
/// `create_missing_parents`, and cleans up any staging file on error so an
/// existing target is never partially or corruptly overwritten.
pub fn write_bytes_atomic(
    path: &Path,
    bytes: &[u8],
    create_missing_parents: bool,
    allow_overwrite: bool,
) -> Result<(), String> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    check_parent_folder(path, create_missing_parents)?;
    check_writable_target(path)?;

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && !parent.exists()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create parent folder {}: {e}", parent.display()))?;
    }

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(".tmp.forge_path.{}.{seq}", std::process::id());
    let temp_path = path.with_file_name(temp_name);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;

    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(format!("Failed to write {}: {err}", path.display()));
    }

    if allow_overwrite {
        if let Err(err) = fs::rename(&temp_path, path) {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("Failed to write {}: {err}", path.display()));
        }
    } else {
        // Publish a complete file without a check-then-overwrite race.
        let link_res = fs::hard_link(&temp_path, path);
        let cleanup_res = fs::remove_file(&temp_path);
        if let Err(err) = link_res {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(format!(
                    "Target exists — refusing to overwrite {}",
                    path.display()
                ));
            }
            return Err(format!("Failed to write {}: {err}", path.display()));
        }
        if let Err(err) = cleanup_res {
            return Err(format!(
                "Failed to clean up staging file {}: {err}",
                temp_path.display()
            ));
        }
    }

    Ok(())
}
