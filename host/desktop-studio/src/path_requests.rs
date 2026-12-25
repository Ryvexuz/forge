//! Pending file and folder path request state (Wave 11).
//!
//! Backs the in-app typed path prompt for project save/open, deliverable
//! exports, and imports, including path normalization, parent folder checks,
//! read-only target protection, atomic writes, and explicit overwrite
//! confirmation.
//!
//! [`PathRequestKind`] holds the prompts the Studio panels list. The documents
//! edited in the DAW, Media, Image, EDA, CAD and Model editors use
//! [`AuthoringPathKind`]. [`PathKind`] is either of them, and every function
//! here takes both. An open request holds a [`PathRequestKind`], whose
//! [`PathRequestKind::Authoring`] carries the kinds of the authoring studios.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const MAX_PATH_CHARS: usize = 1024;
const PROJECT_EXTENSIONS: &[&str] = &["bssession", "bsproject"];
const STEP_EXTENSIONS: &[&str] = &["step", "stp"];

/// Kind of file path requested through the typed path prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathRequestKind {
    /// Save the active Studio project to a chosen `.bssession` or opt-in `.bsproject` path.
    ProjectSaveAs,
    /// Open an existing `.bssession` or `.bsproject` Studio project.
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
    /// The document of an authoring studio. As a [`PathKind`] this is
    /// [`PathKind::Authoring`].
    Authoring(AuthoringPathKind),
}

impl PathRequestKind {
    /// Returns `true` when this request writes a file to disk.
    #[must_use]
    pub const fn is_write(self) -> bool {
        match self {
            Self::ProjectSaveAs
            | Self::ExportCadStep
            | Self::ExportCadStl
            | Self::ExportCadGcode
            | Self::ExportGeoSvg
            | Self::ExportImagePng
            | Self::ExportDccHeroGlb
            | Self::ExportPlayableLevel => true,
            Self::ProjectOpen | Self::ImportDem | Self::ImportObj | Self::ImportGlb => false,
            Self::Authoring(kind) => kind.is_write(),
        }
    }

    /// Returns `true` when this request reads an existing file from disk.
    #[must_use]
    pub const fn is_import(self) -> bool {
        !self.is_write()
    }

    /// Default extension, appended unless the typed name already ends in one
    /// of [`Self::extensions`]. Project names may also keep another extension.
    ///
    /// Imports preserve the exact typed path so missing extensions are not
    /// silently rewritten.
    #[must_use]
    pub const fn default_extension(self) -> Option<&'static str> {
        self.extensions().first().copied()
    }

    /// Extensions a typed name may end in, the default one first. Empty when
    /// the typed name is always used as it is.
    #[must_use]
    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::ProjectSaveAs | Self::ProjectOpen => PROJECT_EXTENSIONS,
            Self::ExportCadStep => STEP_EXTENSIONS,
            Self::ExportCadStl => &["stl"],
            Self::ExportCadGcode => &["nc", "gcode", "ngc", "cnc", "tap"],
            Self::ExportGeoSvg => &["svg"],
            Self::ExportImagePng => &["png"],
            Self::ExportDccHeroGlb => &["glb"],
            Self::ExportPlayableLevel => &["bslevel"],
            Self::ImportDem | Self::ImportObj | Self::ImportGlb => &[],
            Self::Authoring(kind) => kind.extensions(),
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
            Self::Authoring(kind) => kind.title(),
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
            Self::Authoring(kind) => kind.category_header(),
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
            Self::Authoring(kind) => kind.noun(),
        }
    }
}

/// Path requested for a document edited in one of the authoring studios.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthoringPathKind {
    /// Import a WAV file as a take in the open DAW song.
    ImportDawWav,
    /// Export the master of the open DAW song (`.wav`).
    ExportDawWav,
    /// Export master, stems and song of the open DAW song into a new folder.
    ExportDawStems,
    /// Open a DAW song (`.daw`).
    OpenDawSong,
    /// Save the open DAW song (`.daw`).
    SaveDawSong,
    /// Bind the selected Media clip to a video or audio file.
    ImportFootage,
    /// Import a PNG, JPEG or OpenEXR picture as an Image layer.
    ImportPicture,
    /// Export the Media reel as H.264/AAC (`.mp4`).
    ExportMediaMp4,
    /// Export the Media timeline as a CMX 3600 edit list (`.edl`).
    ExportMediaEdl,
    /// Export the board's Gerber and drill files into a new folder.
    ExportEdaGerber,
    /// Open a board document (`.bspcb2`).
    OpenEdaBoard,
    /// Save the open board document (`.bspcb2`).
    SaveEdaBoard,
    /// Export the open CAD part as STEP AP214 (`.step`).
    ExportCadPartStep,
    /// Export a drawing of the open CAD part as DXF R12 (`.dxf`).
    ExportCadPartDxf,
    /// Open an editable model (`.model`).
    OpenModel,
    /// Save the editable model (`.model`).
    SaveModel,
    /// Export a playable game package into a new folder.
    ExportGamePackage,
    /// Light the path traced viewport with an OpenEXR panorama (`.exr`).
    ImportEnvironment,
    /// Set up an elastic study of a Gmsh tetrahedral mesh (`.msh`).
    ImportMshMesh,
    /// Add an OSM, GeoJSON, or GeoPackage vector overlay to the open imported terrain.
    ImportGeoOverlay,
}

impl AuthoringPathKind {
    /// Every kind, for menus and tests.
    pub const ALL: [Self; 20] = [
        Self::ImportDawWav,
        Self::ExportDawWav,
        Self::ExportDawStems,
        Self::OpenDawSong,
        Self::SaveDawSong,
        Self::ImportFootage,
        Self::ImportPicture,
        Self::ExportMediaMp4,
        Self::ExportMediaEdl,
        Self::ExportEdaGerber,
        Self::OpenEdaBoard,
        Self::SaveEdaBoard,
        Self::ExportCadPartStep,
        Self::ExportCadPartDxf,
        Self::OpenModel,
        Self::SaveModel,
        Self::ExportGamePackage,
        Self::ImportEnvironment,
        Self::ImportMshMesh,
        Self::ImportGeoOverlay,
    ];

    /// Returns `true` when this request writes to disk.
    #[must_use]
    pub const fn is_write(self) -> bool {
        !matches!(
            self,
            Self::ImportDawWav
                | Self::OpenDawSong
                | Self::ImportFootage
                | Self::ImportPicture
                | Self::OpenEdaBoard
                | Self::OpenModel
                | Self::ImportEnvironment
                | Self::ImportMshMesh
                | Self::ImportGeoOverlay
        )
    }

    /// Returns `true` when the path names a folder of files. Folder exports
    /// only create a folder or fill an empty one. They never replace files.
    #[must_use]
    pub const fn is_folder(self) -> bool {
        matches!(
            self,
            Self::ExportDawStems | Self::ExportEdaGerber | Self::ExportGamePackage
        )
    }

    /// See [`PathRequestKind::extensions`].
    #[must_use]
    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::ExportDawWav => &["wav"],
            Self::OpenDawSong | Self::SaveDawSong => &["daw"],
            Self::ExportMediaMp4 => &["mp4"],
            Self::ExportMediaEdl => &["edl"],
            Self::OpenEdaBoard | Self::SaveEdaBoard => &["bspcb2"],
            Self::ExportCadPartStep => STEP_EXTENSIONS,
            Self::ExportCadPartDxf => &["dxf"],
            Self::OpenModel | Self::SaveModel => &["model"],
            Self::ImportDawWav
            | Self::ImportFootage
            | Self::ImportPicture
            | Self::ExportDawStems
            | Self::ExportEdaGerber
            | Self::ExportGamePackage
            | Self::ImportEnvironment
            | Self::ImportMshMesh
            | Self::ImportGeoOverlay => &[],
        }
    }

    /// Modal title shown while editing the path.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::ImportDawWav => "Import WAV",
            Self::ExportDawWav => "Export master WAV",
            Self::ExportDawStems => "Export stems to folder",
            Self::OpenDawSong => "Open song",
            Self::SaveDawSong => "Save song as",
            Self::ImportFootage => "Import footage",
            Self::ImportPicture => "Import picture",
            Self::ExportMediaMp4 => "Export MP4",
            Self::ExportMediaEdl => "Export EDL",
            Self::ExportEdaGerber => "Export Gerber to folder",
            Self::OpenEdaBoard => "Open board",
            Self::SaveEdaBoard => "Save board as",
            Self::ExportCadPartStep => "Export part STEP",
            Self::ExportCadPartDxf => "Export part DXF",
            Self::OpenModel => "Open model",
            Self::SaveModel => "Save model as",
            Self::ExportGamePackage => "Export game to folder",
            Self::ImportEnvironment => "Load EXR environment",
            Self::ImportMshMesh => "Study MSH mesh",
            Self::ImportGeoOverlay => "Add Geo overlay",
        }
    }

    /// Short human-readable noun for error messages.
    #[must_use]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::ImportDawWav | Self::ExportDawWav => "WAV",
            Self::ExportDawStems => "stems",
            Self::OpenDawSong | Self::SaveDawSong => "song",
            Self::ImportFootage => "footage",
            Self::ImportPicture => "picture",
            Self::ExportMediaMp4 => "MP4",
            Self::ExportMediaEdl => "EDL",
            Self::ExportEdaGerber => "Gerber",
            Self::OpenEdaBoard | Self::SaveEdaBoard => "board",
            Self::ExportCadPartStep => "STEP",
            Self::ExportCadPartDxf => "DXF",
            Self::OpenModel | Self::SaveModel => "model",
            Self::ExportGamePackage => "game package",
            Self::ImportEnvironment => "EXR",
            Self::ImportMshMesh => "MSH",
            Self::ImportGeoOverlay => "overlay",
        }
    }

    /// Banner header shown above the modal title.
    #[must_use]
    pub const fn category_header(self) -> &'static str {
        match self {
            Self::ImportDawWav
            | Self::ImportFootage
            | Self::ImportPicture
            | Self::ImportEnvironment
            | Self::ImportMshMesh
            | Self::ImportGeoOverlay => "B R O A D S W O R D    /    I M P O R T",
            Self::OpenDawSong
            | Self::SaveDawSong
            | Self::OpenEdaBoard
            | Self::SaveEdaBoard
            | Self::OpenModel
            | Self::SaveModel => "B R O A D S W O R D    /    D O C U M E N T",
            _ => "B R O A D S W O R D    /    E X P O R T",
        }
    }
}

/// Any path request: a Studio one or one for an authored document.
/// A document request compares equal whether supplied directly or wrapped
/// in the active prompt's [`PathRequestKind::Authoring`] variant.
#[derive(Clone, Copy, Debug, Eq)]
pub enum PathKind {
    Studio(PathRequestKind),
    Authoring(AuthoringPathKind),
}

impl From<PathRequestKind> for PathKind {
    fn from(kind: PathRequestKind) -> Self {
        match kind {
            PathRequestKind::Authoring(kind) => Self::Authoring(kind),
            kind => Self::Studio(kind),
        }
    }
}

impl From<PathKind> for PathRequestKind {
    fn from(kind: PathKind) -> Self {
        kind.request()
    }
}

impl From<AuthoringPathKind> for PathRequestKind {
    fn from(kind: AuthoringPathKind) -> Self {
        Self::Authoring(kind)
    }
}

impl From<AuthoringPathKind> for PathKind {
    fn from(kind: AuthoringPathKind) -> Self {
        Self::Authoring(kind)
    }
}

impl PartialEq for PathKind {
    fn eq(&self, other: &Self) -> bool {
        self.request() == other.request()
    }
}

impl PartialEq<PathRequestKind> for PathKind {
    fn eq(&self, other: &PathRequestKind) -> bool {
        self.request() == *other
    }
}

impl PartialEq<PathKind> for PathRequestKind {
    fn eq(&self, other: &PathKind) -> bool {
        other == self
    }
}

impl PartialEq<AuthoringPathKind> for PathRequestKind {
    fn eq(&self, other: &AuthoringPathKind) -> bool {
        *self == Self::Authoring(*other)
    }
}

impl PartialEq<PathRequestKind> for AuthoringPathKind {
    fn eq(&self, other: &PathRequestKind) -> bool {
        other == self
    }
}

impl PartialEq<AuthoringPathKind> for PathKind {
    fn eq(&self, other: &AuthoringPathKind) -> bool {
        self.request() == *other
    }
}

impl PartialEq<PathKind> for AuthoringPathKind {
    fn eq(&self, other: &PathKind) -> bool {
        other == self
    }
}

impl PathKind {
    /// Every spelling of a request has one representation in the prompt.
    const fn request(self) -> PathRequestKind {
        match self {
            Self::Studio(kind) => kind,
            Self::Authoring(kind) => PathRequestKind::Authoring(kind),
        }
    }

    /// Returns `true` when this request writes to disk.
    #[must_use]
    pub const fn is_write(self) -> bool {
        self.request().is_write()
    }

    /// See [`AuthoringPathKind::is_folder`].
    #[must_use]
    pub const fn is_folder(self) -> bool {
        match self.request() {
            PathRequestKind::Authoring(kind) => kind.is_folder(),
            _ => false,
        }
    }

    /// See [`PathRequestKind::extensions`].
    #[must_use]
    pub const fn extensions(self) -> &'static [&'static str] {
        self.request().extensions()
    }

    /// Modal title shown while editing the path.
    #[must_use]
    pub const fn title(self) -> &'static str {
        self.request().title()
    }

    /// Banner header shown above the modal title.
    #[must_use]
    pub const fn category_header(self) -> &'static str {
        self.request().category_header()
    }

    /// Short human-readable noun for error messages.
    #[must_use]
    pub const fn noun(self) -> &'static str {
        self.request().noun()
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
    pub kind: PathKind,
    pub path: PathBuf,
    pub overwrote_existing: bool,
}

/// Result returned by submitting a path request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathRequestOutcome {
    /// The request completed against `path`.
    Completed {
        kind: PathKind,
        path: PathBuf,
        overwrote_existing: bool,
    },
    /// Target exists; the prompt is now awaiting explicit overwrite confirmation.
    NeedsOverwriteConfirmation { kind: PathKind, path: PathBuf },
    /// Opening a project with unsaved changes; awaiting discard confirmation.
    NeedsDiscardConfirmation { path: PathBuf, unsaved: String },
}

/// Holds the active typed path prompt and most recent completed path request.
#[derive(Debug, Default, Clone)]
pub struct PathRequestState {
    active: Option<ActivePathRequest>,
    last_completed: Option<CompletedPathRequest>,
    // A folder view retains this token. Copy on write retires it on edits or
    // replacement, without allocating for every ordinary keystroke.
    pub(crate) identity: std::sync::Arc<()>,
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

    /// Returns the active Studio request kind. `None` when no request is open
    /// or it is an [`AuthoringPathKind`], see [`Self::path_kind`].
    #[must_use]
    pub fn kind(&self) -> Option<PathRequestKind> {
        match self.path_kind()? {
            PathKind::Studio(kind) => Some(kind),
            PathKind::Authoring(_) => None,
        }
    }

    /// Returns the active request kind, if any.
    #[must_use]
    pub fn path_kind(&self) -> Option<PathKind> {
        self.active.as_ref().map(|req| req.kind.into())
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
    pub fn open(&mut self, kind: impl Into<PathKind>, initial_text: impl Into<String>) {
        self.open_with_options(kind, initial_text, PathRequestOptions::default());
    }

    /// Opens a new path request with explicit options.
    pub fn open_with_options(
        &mut self,
        kind: impl Into<PathKind>,
        initial_text: impl Into<String>,
        options: PathRequestOptions,
    ) {
        std::sync::Arc::make_mut(&mut self.identity);
        self.active = Some(ActivePathRequest {
            kind: kind.into().into(),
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
            std::sync::Arc::make_mut(&mut self.identity);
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
            std::sync::Arc::make_mut(&mut self.identity);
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
            std::sync::Arc::make_mut(&mut self.identity);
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
        kind: PathKind,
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

/// Whether the text after a name's last dot reads as a file extension, such as
/// `bs`, and not as part of the name, such as the `2` of `part v1.2`: two or
/// more ASCII letters and digits, starting with a letter.
fn is_file_extension(text: &str) -> bool {
    text.len() >= 2
        && text.starts_with(|c: char| c.is_ascii_alphabetic())
        && text.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Normalizes a user-typed path string for `kind`.
///
/// Preserves spaces inside folder and file names, strips matching outer
/// single or double quotes, rejects empty/directory/NUL inputs, and appends the
/// default extension unless the name ends in one of [`PathKind::extensions`].
/// Other dots belong to the name: `part v1.2` becomes `part v1.2.step`.
///
/// A project may use another extension, so `scene.bs` also stays as typed: two
/// or more letters and digits after the last dot, starting with a letter.
///
/// A path to open is kept as typed when only that exact file exists.
/// Normalization leaves device-name and other platform-specific restrictions
/// to the caller. It does not authorize a target for writing.
pub fn normalize_request_path(kind: impl Into<PathKind>, raw: &str) -> Result<PathBuf, String> {
    let kind = kind.into();
    let is_project = kind == PathRequestKind::ProjectSaveAs || kind == PathRequestKind::ProjectOpen;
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
        return Err(if is_project {
            "Type a project path".into()
        } else if kind.is_folder() {
            "Type a folder path".into()
        } else {
            "Type a file path".into()
        });
    }
    if unquoted.contains('\0') {
        return Err("Path contains an invalid NUL character".into());
    }
    if kind.is_folder() {
        let folder = PathBuf::from(unquoted.trim_end_matches(std::path::is_separator));
        if folder.file_name().is_none() {
            return Err("Type a name for the new folder".into());
        }
        return Ok(folder);
    }
    if unquoted.ends_with('/') || unquoted.ends_with('\\') {
        return Err("Type a file name, not a folder".into());
    }
    let path = PathBuf::from(unquoted);
    if path.file_name().is_none() {
        return Err("Type a file name, not a folder".into());
    }
    let has_extension = path.extension().is_some_and(|typed| {
        kind.extensions()
            .iter()
            .any(|ext| typed.eq_ignore_ascii_case(ext))
            || (is_project && typed.to_str().is_some_and(is_file_extension))
    });
    let Some(default) = kind.extensions().first().filter(|_| !has_extension) else {
        return Ok(path);
    };
    let dot = if unquoted.ends_with('.') { "" } else { "." };
    let with_extension = PathBuf::from(format!("{unquoted}{dot}{default}"));
    if !kind.is_write() && path.is_file() && !with_extension.is_file() {
        return Ok(path);
    }
    Ok(with_extension)
}

/// Validates that a read/import path refers to an existing regular file.
pub fn validate_read_target(kind: impl Into<PathKind>, path: &Path) -> Result<(), String> {
    let kind = kind.into();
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

/// Accepts a folder export target that does not exist yet or is an empty folder.
pub fn check_new_folder_target(path: &Path) -> Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !meta.is_dir() {
        return Err(format!("Target path is not a folder: {}", path.display()));
    }
    let mut entries =
        fs::read_dir(path).map_err(|e| format!("Failed to read folder {}: {e}", path.display()))?;
    if entries.next().is_some() {
        return Err(format!(
            "Folder is not empty — refusing to overwrite {}. Choose a new or empty folder",
            path.display()
        ));
    }
    Ok(())
}

fn create_parent_folder(path: &Path) -> Result<(), String> {
    match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create parent folder {}: {e}", parent.display())),
        None => Ok(()),
    }
}

/// An unused hidden name beside `path`, so publishing stays on one filesystem.
fn staging_path(path: &Path) -> PathBuf {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let target = path.file_name().map(|leaf| leaf.to_string_lossy());
    loop {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!(".tmp.forge_path.{}.{seq}", std::process::id());
        // The chosen output may itself be an unused temporary-looking name.
        // Keep it out of the staging cleanup path, including Windows aliases.
        if target.as_deref().is_some_and(|leaf| {
            leaf.trim_end_matches([' ', '.'])
                .eq_ignore_ascii_case(&name)
        }) {
            continue;
        }
        let staged = path.with_file_name(name);
        if !target_exists(&staged) {
            return staged;
        }
    }
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file.
///
/// When `allow_overwrite` is `true`, publishes by renaming the staging file
/// over `path`. When `allow_overwrite` is `false`, a file that exists or is
/// created concurrently is never overwritten, see [`write_new_bytes_with_link`].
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
    write_bytes_atomic_checked(
        path,
        bytes,
        create_missing_parents,
        allow_overwrite,
        |_, _| Ok(()),
    )
}

/// Revalidate a caller's destination after the full write and sync, while
/// the staging handle is still owned. A rejected check follows the same
/// cleanup path as a failed sync. On overwrite, a check and the final rename
/// are separate operations. This cannot exclude another process racing them.
pub(crate) fn write_bytes_atomic_checked(
    path: &Path,
    bytes: &[u8],
    create_missing_parents: bool,
    allow_overwrite: bool,
    before_publish: impl FnOnce(&Path, &File) -> Result<(), String>,
) -> Result<(), String> {
    write_file_staged(path, create_missing_parents, allow_overwrite, |staged| {
        write_staged_bytes(staged, bytes, |file| {
            before_publish(staged, file).map_err(io::Error::other)
        })
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))
    })
}

/// Writes `bytes` to the new file `path`, publishing it with `link` (normally
/// [`std::fs::hard_link`]).
///
/// A hard link publishes the complete file and fails if `path` exists. FAT,
/// exFAT and some network drives have no hard links. There `path` is created
/// exclusively and filled from the staging file, which also refuses an existing
/// file. The new file is removed again if filling it fails.
pub fn write_new_bytes_with_link(
    path: &Path,
    bytes: &[u8],
    create_missing_parents: bool,
    link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<(), String> {
    write_file_with_link(
        path,
        create_missing_parents,
        false,
        |staged| {
            write_staged_bytes(staged, bytes, |_| Ok(()))
                .map_err(|e| format!("Failed to write {}: {e}", path.display()))
        },
        link,
    )
}

/// Build a complete file beside the destination, then publish it. A builder
/// that fails owns its partial output. The staging name may already have been
/// taken by another writer, in which case there is nothing of ours to unlink.
pub(crate) fn write_file_staged<T>(
    path: &Path,
    create_missing_parents: bool,
    allow_overwrite: bool,
    build: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    write_file_with_link(
        path,
        create_missing_parents,
        allow_overwrite,
        build,
        |a, b| fs::hard_link(a, b),
    )
}

fn write_file_with_link<T>(
    path: &Path,
    create_missing_parents: bool,
    allow_overwrite: bool,
    build: impl FnOnce(&Path) -> Result<T, String>,
    link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<T, String> {
    check_parent_folder(path, create_missing_parents)?;
    check_writable_target(path)?;
    create_parent_folder(path)?;
    let staged = staging_path(path);
    let value = build(&staged)?;
    let owner_meta = staged
        .symlink_metadata()
        .map_err(|e| format!("Inspect staged file {}: {e}", staged.display()))?;
    if !owner_meta.is_file() {
        return Err(format!(
            "Staged output is not a regular file: {}",
            staged.display()
        ));
    }
    let owner = OwnedFile::from_path(&staged, &owner_meta)
        .map_err(|e| format!("Inspect staged file {}: {e}", staged.display()))?;
    let result = if allow_overwrite {
        match fs::rename(&staged, path) {
            Ok(()) => return Ok(value), // The staging name is free for others.
            Err(e) => Err(format!("Failed to write {}: {e}", path.display())),
        }
    } else {
        publish_new_file(&staged, path, link)
    };
    cleanup_owned_file(&staged, &owner);
    result.map(|()| value)
}

/// Lets `build` create and fill a staging folder beside `path`, then renames
/// it into place. `path` must be missing or an empty folder, also at the end.
pub(crate) fn write_folder_staged<T>(
    path: &Path,
    create_missing_parents: bool,
    build: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    check_parent_folder(path, create_missing_parents)?;
    check_new_folder_target(path)?;
    create_parent_folder(path)?;
    let staged = staging_path(path);
    let result = build(&staged).and_then(|value| {
        // Renaming a folder replaces an empty folder on Unix and nothing on
        // Windows. Neither replaces a file or a folder with content.
        if cfg!(windows) && path.is_dir() {
            fs::remove_dir(path)
                .map_err(|e| format!("Failed to replace folder {}: {e}", path.display()))?;
        }
        foundation::path::rename_folder(&staged, path)
            .map_err(|e| format!("Failed to write folder {}: {e}", path.display()))?;
        Ok(value)
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&staged);
    }
    result
}

fn write_staged_bytes(
    staged: &Path,
    bytes: &[u8],
    before_publish: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| before_publish(&file));
    if result.is_err()
        && let Ok(owner) = OwnedFile::from_file(&file)
    {
        cleanup_owned_file(staged, &owner);
    }
    result
}

fn publish_new_file(
    staged: &Path,
    path: &Path,
    link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<(), String> {
    let published = match link(staged, path) {
        // Drives report missing hard link support in different ways. If the
        // folder itself is unusable, creating the file reports that.
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => copy_to_new_file(staged, path),
        done => done,
    };
    published.map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            format!("Target exists — refusing to overwrite {}", path.display())
        } else {
            format!("Failed to write {}: {e}", path.display())
        }
    })
}

fn copy_to_new_file(staged: &Path, path: &Path) -> io::Result<()> {
    let mut from = File::open(staged)?;
    let mut to = OpenOptions::new().write(true).create_new(true).open(path)?;
    let copied = io::copy(&mut from, &mut to).and_then(|_| to.sync_all());
    if copied.is_err()
        && let Ok(owner) = OwnedFile::from_file(&to)
    {
        cleanup_owned_file(path, &owner);
    }
    copied
}

/// Captured identity and metadata for a staged file owned by this process.
pub(crate) struct OwnedFile {
    id: foundation::file_id::FileId,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl OwnedFile {
    pub(crate) fn from_file(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        Ok(Self {
            id: foundation::file_id::FileId::from_file(file)?,
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    fn from_path(path: &Path, meta: &fs::Metadata) -> io::Result<Self> {
        Ok(Self {
            id: foundation::file_id::FileId::from_path(path)?,
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

/// Match the staging name to the file we opened before publishing or
/// cleaning it up. The check and the final filesystem call are separate.
pub(crate) fn check_owned_file(path: &Path, owner: &OwnedFile) -> io::Result<()> {
    let current = path.symlink_metadata()?;
    let same = foundation::file_id::FileId::from_path(path)? == owner.id
        && if cfg!(unix) {
            true
        } else {
            owner.len == current.len() && owner.modified == current.modified().ok()
        };
    if !current.is_file() || !same {
        return Err(io::Error::other("file changed, leaving it in place"));
    }
    Ok(())
}

/// Cleanup cannot change an already committed write into an error. Also do
/// not remove a different file occupying the now-public staging name.
pub(crate) fn cleanup_owned_file(path: &Path, owner: &OwnedFile) {
    let remove = || -> io::Result<()> {
        check_owned_file(path, owner)?;
        fs::remove_file(path)
    };
    if let Err(e) = remove()
        && e.kind() != io::ErrorKind::NotFound
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Could not clean up {}: {e}",
            path.display()
        );
    }
}
