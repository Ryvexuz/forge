//! Safe import validation and optional staging for generated asset artifacts.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Read, Seek};
use std::path::{Component, Path, PathBuf};

use agent_api::asset_gen::adapters::MAX_RESPONSE_BYTES;
use agent_api::asset_gen::{AssetGenArtifact, AssetGenArtifactKind, AssetGenJobId, sha256_hex};
use foundation::json::JsonValue;

use crate::agent_studio_tools::access::is_link;
use crate::bridge_support::{ensure_output_dir, validate_output_dir};

/// Largest artifact file read back from disk for import (the adapters' response-size cap).
pub const MAX_SAVED_ARTIFACT_BYTES: usize = MAX_RESPONSE_BYTES;

/// Studio destinations that can receive a generated asset artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StudioImportTarget {
    DccScene,
    ImageCanvas,
    MaterialTexture,
    GameAssets,
    MediaLibrary,
    CadReference,
}

impl StudioImportTarget {
    /// All supported import targets in deterministic display order.
    pub const ALL: [Self; 6] = [
        Self::DccScene,
        Self::ImageCanvas,
        Self::MaterialTexture,
        Self::GameAssets,
        Self::MediaLibrary,
        Self::CadReference,
    ];

    /// Stable snake_case identifier used in URIs, staging subdirectories, and JSON.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::DccScene => "dcc_scene",
            Self::ImageCanvas => "image_canvas",
            Self::MaterialTexture => "material_texture",
            Self::GameAssets => "game_assets",
            Self::MediaLibrary => "media_library",
            Self::CadReference => "cad_reference",
        }
    }

    /// Human-readable label for studio UI controls.
    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::DccScene => "DCC Scene",
            Self::ImageCanvas => "Image Canvas",
            Self::MaterialTexture => "Material Texture",
            Self::GameAssets => "Game Assets",
            Self::MediaLibrary => "Media Library",
            Self::CadReference => "CAD Reference",
        }
    }
}

impl fmt::Display for StudioImportTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Record produced after validating (and optionally staging) an imported artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetImportRecord {
    pub artifact_id: String,
    pub job_id: AssetGenJobId,
    pub target: StudioImportTarget,
    pub asset_uri: String,
    pub saved_path: Option<PathBuf>,
    pub kind: AssetGenArtifactKind,
    pub sha256_hex: String,
    pub byte_len: usize,
}

impl AssetImportRecord {
    /// Serializes the import record into a deterministic `JsonValue`.
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert(
            "artifact_id".into(),
            JsonValue::String(self.artifact_id.clone()),
        );
        map.insert("job_id".into(), JsonValue::String(self.job_id.0.clone()));
        map.insert(
            "target".into(),
            JsonValue::String(self.target.as_str().to_owned()),
        );
        map.insert(
            "asset_uri".into(),
            JsonValue::String(self.asset_uri.clone()),
        );
        map.insert(
            "saved_path".into(),
            self.saved_path.as_ref().map_or(JsonValue::Null, |path| {
                JsonValue::String(path.to_string_lossy().into_owned())
            }),
        );
        map.insert(
            "kind".into(),
            JsonValue::String(self.kind.as_str().to_owned()),
        );
        map.insert(
            "sha256_hex".into(),
            JsonValue::String(self.sha256_hex.clone()),
        );
        map.insert("byte_len".into(), usize_to_json(self.byte_len));
        JsonValue::Object(map)
    }
}

/// Error returned when validating, hashing, or staging an artifact import fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactImportError {
    IncompatibleTarget {
        kind: AssetGenArtifactKind,
        target: StudioImportTarget,
    },
    UnsafeFilename {
        raw: String,
        reason: String,
    },
    StagingIo {
        path: PathBuf,
        message: String,
    },
    HashMismatch {
        expected: String,
        actual: String,
    },
    /// A saved-artifact descriptor (e.g. an `asset_gen` tool result entry) is malformed.
    InvalidDescriptor {
        reason: String,
    },
    /// A saved artifact file is missing, a symlink or non-file, outside its root, or too large.
    InvalidSource {
        path: PathBuf,
        reason: String,
    },
}

impl fmt::Display for ArtifactImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncompatibleTarget { kind, target } => {
                write!(
                    f,
                    "artifact kind '{}' cannot be imported into target '{}'",
                    kind.as_str(),
                    target.as_str()
                )
            }
            Self::UnsafeFilename { raw, reason } => {
                write!(f, "unsafe artifact filename {raw:?}: {reason}")
            }
            Self::StagingIo { path, message } => {
                write!(
                    f,
                    "failed staging artifact at '{}': {message}",
                    path.display()
                )
            }
            Self::HashMismatch { expected, actual } => {
                write!(
                    f,
                    "artifact sha256 mismatch: expected {expected}, got {actual}"
                )
            }
            Self::InvalidDescriptor { reason } => {
                write!(f, "invalid saved-artifact descriptor: {reason}")
            }
            Self::InvalidSource { path, reason } => {
                write!(f, "invalid saved artifact '{}': {reason}", path.display())
            }
        }
    }
}

impl Error for ArtifactImportError {}

/// An artifact that an external producer already wrote to disk, such as one entry of the
/// `artifacts` array returned by `agent-model`'s `asset_gen` MCP tool when called with
/// `save_rel_path` under its `--out` root. Load it with
/// [`ArtifactImporter::load_saved_artifact`] before importing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedArtifactRef {
    pub id: String,
    pub kind: AssetGenArtifactKind,
    pub mime_type: String,
    pub filename: String,
    /// Digest claimed by the producer; verified against the file bytes on import.
    pub sha256_hex: String,
    pub saved_path: PathBuf,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl SavedArtifactRef {
    /// Parses one saved artifact entry (`id`, `kind`, `mime_type`, `filename`, `sha256_hex`,
    /// `saved_path`, optional `width`/`height`) as produced by the `asset_gen` MCP tool.
    pub fn from_tool_json(entry: &JsonValue) -> Result<Self, ArtifactImportError> {
        let field = |key: &str| -> Result<&str, ArtifactImportError> {
            entry
                .get(key)
                .and_then(JsonValue::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| ArtifactImportError::InvalidDescriptor {
                    reason: format!("missing or empty string field '{key}'"),
                })
        };
        let dimension = |key: &str| -> Result<Option<u32>, ArtifactImportError> {
            match entry.get(key) {
                None | Some(JsonValue::Null) => Ok(None),
                Some(value) => value
                    .as_i64()
                    .and_then(|v| u32::try_from(v).ok())
                    .map(Some)
                    .ok_or_else(|| ArtifactImportError::InvalidDescriptor {
                        reason: format!("field '{key}' must be a non-negative 32-bit integer"),
                    }),
            }
        };

        let kind_name = field("kind")?;
        let kind = AssetGenArtifactKind::from_name(kind_name).ok_or_else(|| {
            ArtifactImportError::InvalidDescriptor {
                reason: format!("unknown artifact kind '{kind_name}'"),
            }
        })?;
        let sha = field("sha256_hex")?;
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ArtifactImportError::InvalidDescriptor {
                reason: "field 'sha256_hex' must be 64 hex digits".to_owned(),
            });
        }
        Ok(Self {
            id: field("id")?.to_owned(),
            kind,
            mime_type: field("mime_type")?.to_owned(),
            filename: field("filename")?.to_owned(),
            sha256_hex: sha.to_ascii_lowercase(),
            saved_path: PathBuf::from(field("saved_path")?),
            width: dimension("width")?,
            height: dimension("height")?,
        })
    }
}

/// Validates and optionally stages generated artifacts into studio destinations.
#[derive(Debug, Default, Clone)]
pub struct ArtifactImporter;

impl ArtifactImporter {
    /// Creates a new artifact importer.
    pub fn new() -> Self {
        Self
    }

    /// Returns whether an artifact of `kind` is allowed to import into `target`.
    pub fn is_compatible(kind: AssetGenArtifactKind, target: StudioImportTarget) -> bool {
        match kind {
            AssetGenArtifactKind::MeshGlb | AssetGenArtifactKind::MeshObj => matches!(
                target,
                StudioImportTarget::DccScene
                    | StudioImportTarget::GameAssets
                    | StudioImportTarget::CadReference
            ),
            AssetGenArtifactKind::ImagePng
            | AssetGenArtifactKind::ImageRgba
            | AssetGenArtifactKind::MaskPng => matches!(
                target,
                StudioImportTarget::ImageCanvas
                    | StudioImportTarget::MaterialTexture
                    | StudioImportTarget::MediaLibrary
                    | StudioImportTarget::GameAssets
                    | StudioImportTarget::DccScene
            ),
            AssetGenArtifactKind::MetadataJson => matches!(
                target,
                StudioImportTarget::DccScene
                    | StudioImportTarget::GameAssets
                    | StudioImportTarget::MediaLibrary
                    | StudioImportTarget::CadReference
            ),
        }
    }

    /// Checks compatibility between `kind` and `target`.
    pub fn validate_compatibility(
        kind: AssetGenArtifactKind,
        target: StudioImportTarget,
    ) -> Result<(), ArtifactImportError> {
        if Self::is_compatible(kind, target) {
            Ok(())
        } else {
            Err(ArtifactImportError::IncompatibleTarget { kind, target })
        }
    }

    /// Validates that `raw` is a safe single path component with no traversal or control bytes.
    pub fn sanitize_filename(raw: &str) -> Result<String, ArtifactImportError> {
        let reject = |reason: &str| {
            Err(ArtifactImportError::UnsafeFilename {
                raw: raw.to_owned(),
                reason: reason.to_owned(),
            })
        };

        if raw.is_empty() || raw.trim().is_empty() {
            return reject("filename must not be empty or whitespace");
        }
        if raw.contains('\0') {
            return reject("filename must not contain null bytes");
        }
        if raw.chars().any(char::is_control) {
            return reject("filename must not contain control characters");
        }
        if raw.contains('/') || raw.contains('\\') {
            return reject("filename must not contain path separators");
        }
        if matches!(raw, "." | "..") {
            return reject("filename must not be '.' or '..'");
        }
        let bytes = raw.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return reject("filename must not start with a Windows drive prefix");
        }
        if raw.starts_with('.') || raw.ends_with('.') {
            return reject("filename must not start or end with '.'");
        }
        if raw.starts_with(' ') || raw.ends_with(' ') {
            return reject("filename must not start or end with whitespace");
        }

        let mut components = Path::new(raw).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(_)), None) => Ok(raw.to_owned()),
            _ => reject("filename must resolve to a single normal path component"),
        }
    }

    /// Builds the canonical `assetdb://generated/<target>/<safe_filename>` URI.
    pub fn asset_uri(target: StudioImportTarget, safe_filename: &str) -> String {
        format!("assetdb://generated/{}/{safe_filename}", target.as_str())
    }

    /// Reads a saved artifact back from disk, confined to `source_root` (the producer's output
    /// root, e.g. the `--out` directory of `forge-model serve --mcp`).
    ///
    /// The file must be a regular file (not a symlink) that resolves inside `source_root` and is
    /// at most [`MAX_SAVED_ARTIFACT_BYTES`]. The returned artifact keeps the producer's claimed
    /// digest, so [`Self::import_artifact`] rejects files whose bytes no longer match it.
    pub fn load_saved_artifact(
        source_root: &Path,
        saved: &SavedArtifactRef,
    ) -> Result<AssetGenArtifact, ArtifactImportError> {
        let path = saved.saved_path.as_path();
        let reject = |reason: String| ArtifactImportError::InvalidSource {
            path: path.to_owned(),
            reason,
        };

        if saved.sha256_hex.len() != 64 || !saved.sha256_hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(reject(
                "saved artifact must include its SHA-256 digest".to_owned(),
            ));
        }
        let meta = fs::symlink_metadata(path).map_err(|err| reject(err.to_string()))?;
        if is_link(&meta) {
            return Err(reject("saved artifact must not be a symlink".to_owned()));
        }
        if !meta.is_file() {
            return Err(reject("saved artifact is not a regular file".to_owned()));
        }
        let canon_root =
            foundation::path::canonicalize(source_root).map_err(|err| ArtifactImportError::InvalidSource {
                path: source_root.to_owned(),
                reason: format!("source root is not accessible: {err}"),
            })?;
        let canon_path = foundation::path::canonicalize(path).map_err(|err| reject(err.to_string()))?;
        if !canon_path.starts_with(&canon_root) {
            return Err(reject(format!(
                "saved artifact is outside source root '{}'",
                canon_root.display()
            )));
        }

        let meta_id = foundation::file_id::FileId::from_path(path).map_err(|err| reject(err.to_string()))?;
        let limit = MAX_SAVED_ARTIFACT_BYTES as u64;
        if meta.len() > limit {
            return Err(reject(format!(
                "saved artifact is {} bytes, above the {MAX_SAVED_ARTIFACT_BYTES}-byte limit",
                meta.len()
            )));
        }
        let source = ArtifactFile::open(&canon_path).map_err(reject)?;
        if meta_id != source.original_id {
            return Err(reject("saved artifact changed while opening".into()));
        }
        let mut bytes = Vec::new();
        (&source.file)
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| reject(err.to_string()))?;
        if bytes.len() > MAX_SAVED_ARTIFACT_BYTES {
            return Err(reject(format!(
                "saved artifact grew above the {MAX_SAVED_ARTIFACT_BYTES}-byte limit while reading"
            )));
        }

        source.check_name().map_err(reject)?;
        if foundation::path::canonicalize(path).map_err(|err| reject(err.to_string()))? != canon_path
            || foundation::path::canonicalize(source_root).map_err(|err| reject(err.to_string()))? != canon_root
        {
            return Err(reject("saved artifact moved during import".into()));
        }
        Ok(AssetGenArtifact {
            id: saved.id.clone(),
            kind: saved.kind,
            mime_type: saved.mime_type.clone(),
            filename: saved.filename.clone(),
            bytes,
            sha256_hex: saved.sha256_hex.clone(),
            width: saved.width,
            height: saved.height,
            metadata: BTreeMap::new(),
        })
    }

    /// Validates compatibility, filename safety, and SHA-256 digest, optionally staging bytes.
    pub fn import_artifact(
        &self,
        job_id: &AssetGenJobId,
        artifact: &AssetGenArtifact,
        target: StudioImportTarget,
        staging_dir: Option<&Path>,
    ) -> Result<AssetImportRecord, ArtifactImportError> {
        self.import_with_history(job_id, artifact, target, staging_dir, &[])
    }

    pub(super) fn verify_payload(
        artifact: &AssetGenArtifact,
    ) -> Result<String, ArtifactImportError> {
        Self::sanitize_filename(&artifact.filename)?;
        let actual = sha256_hex(&artifact.bytes);
        // Low-level callers may supply raw bytes without a digest. Saved descriptors
        // always have one, even when constructed directly by a caller.
        if !artifact.sha256_hex.is_empty() && !artifact.sha256_hex.eq_ignore_ascii_case(&actual) {
            return Err(ArtifactImportError::HashMismatch {
                expected: artifact.sha256_hex.clone(),
                actual,
            });
        }
        Ok(actual)
    }

    pub(super) fn import_with_history(
        &self,
        job_id: &AssetGenJobId,
        artifact: &AssetGenArtifact,
        target: StudioImportTarget,
        staging_dir: Option<&Path>,
        history: &[AssetImportRecord],
    ) -> Result<AssetImportRecord, ArtifactImportError> {
        Self::validate_compatibility(artifact.kind, target)?;
        let digest = Self::verify_payload(artifact)?;
        let asset_uri = Self::asset_uri(target, &artifact.filename);
        // A previously issued URI remains bound even if its file was removed.
        if history.iter().any(|old| {
            old.asset_uri == asset_uri
                && (old.kind != artifact.kind
                    || old.byte_len != artifact.bytes.len()
                    || old.sha256_hex != digest)
        }) {
            return Err(ArtifactImportError::InvalidDescriptor {
                reason: format!("{asset_uri} is already bound to another artifact"),
            });
        }
        let saved_path = staging_dir
            .map(|root| {
                stage_artifact_bytes(root, target, &artifact.filename, &artifact.bytes, &digest)
            })
            .transpose()?;
        Ok(AssetImportRecord {
            artifact_id: artifact.id.clone(),
            job_id: job_id.clone(),
            target,
            asset_uri,
            saved_path,
            kind: artifact.kind,
            sha256_hex: digest,
            byte_len: artifact.bytes.len(),
        })
    }
}

fn stage_artifact_bytes(
    root: &Path,
    target: StudioImportTarget,
    safe_filename: &str,
    bytes: &[u8],
    digest: &str,
) -> Result<PathBuf, ArtifactImportError> {
    let dir = root.join(target.as_str());
    let dest = dir.join(safe_filename);
    let reject = |message: String| ArtifactImportError::StagingIo {
        path: dest.clone(),
        message,
    };
    #[cfg(windows)]
    refuse_reparse_directories(&dir).map_err(reject)?;
    ensure_output_dir(&dir).map_err(|err| reject(err.to_string()))?;
    match dest.symlink_metadata() {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // Publish through a private sibling. Never truncate, rename over or
            // remove a file that another job may already have staged.
            crate::path_requests::write_bytes_atomic(&dest, bytes, false, false).map_err(reject)?;
        }
        Err(err) => return Err(reject(err.to_string())),
    }
    // Verify existing and newly published names alike. An identical repeat
    // leaves the original file (including any other hard links) untouched.
    ArtifactFile::open(&dest)
        .and_then(|mut file| file.verify(bytes.len(), digest))
        .map_err(reject)?;
    Ok(dest)
}

/// Keep the descriptor alive across decoding. A new object at the same name,
/// or an edit to the original object, cannot change the source of a plan.
pub(super) struct ArtifactFile {
    path: PathBuf,
    parent_id: foundation::file_id::FileId,
    original_id: foundation::file_id::FileId,
    original: fs::Metadata,
    pub(super) file: fs::File,
}

#[cfg(windows)]
fn refuse_reparse_directories(dir: &Path) -> Result<(), String> {
    // Directory junctions need not report themselves as symlinks.
    let mut prefix = PathBuf::new();
    for component in dir.components() {
        prefix.push(component);
        if matches!(component, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        match prefix.symlink_metadata() {
            Ok(meta) if is_link(&meta) => {
                return Err(format!("refusing link at {}", prefix.display()));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(())
}

fn artifact_meta(
    path: &Path,
) -> Result<(foundation::file_id::FileId, foundation::file_id::FileId, fs::Metadata), String> {
    let dir = path.parent().ok_or("staged path has no directory")?;
    #[cfg(windows)]
    refuse_reparse_directories(dir)?;
    validate_output_dir(dir).map_err(|err| err.to_string())?;
    let parent = dir.symlink_metadata().map_err(|err| err.to_string())?;
    let meta = path.symlink_metadata().map_err(|err| err.to_string())?;
    if is_link(&parent) || is_link(&meta) || !meta.is_file() {
        return Err("expected a regular artifact file without links".into());
    }
    let parent_id = foundation::file_id::FileId::from_path(dir).map_err(|err| err.to_string())?;
    let meta_id = foundation::file_id::FileId::from_path(path).map_err(|err| err.to_string())?;
    Ok((parent_id, meta_id, meta))
}

impl ArtifactFile {
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let (parent_id, original_id, original) = artifact_meta(&path)?;
        let file = fs::File::open(&path).map_err(|err| err.to_string())?;
        let opened = file.metadata().map_err(|err| err.to_string())?;
        let opened_id =
            foundation::file_id::FileId::from_file(&file).map_err(|err| err.to_string())?;
        if !opened.is_file() || original_id != opened_id {
            return Err("artifact file changed while opening".into());
        }
        Ok(Self {
            path,
            parent_id,
            original_id,
            original,
            file,
        })
    }

    pub(super) fn len(&self) -> u64 {
        self.original.len()
    }

    pub(super) fn check_name(&self) -> Result<(), String> {
        let (parent_id, meta_id, meta) = artifact_meta(&self.path)?;
        if self.parent_id != parent_id
            || self.original_id != meta_id
            || self.len() != meta.len()
            || self.original.modified().ok() != meta.modified().ok()
        {
            return Err("artifact file changed before adoption".into());
        }
        Ok(())
    }

    pub(super) fn verify(&mut self, len: usize, digest: &str) -> Result<(), String> {
        self.check_name()?;
        if self.len() != len as u64 {
            return Err("staged file has a different length".into());
        }
        // Digest the held file again to catch in-place edits with restored
        // timestamps. The decoder and DB always use the first verified buffer.
        self.file.rewind().map_err(|e| e.to_string())?;
        let (count, actual) =
            foundation::sha256::sha256_reader(&mut (&self.file).take(self.len().saturating_add(1)))
                .map_err(|e| e.to_string())?;
        if count != self.len() || !actual.eq_ignore_ascii_case(digest) {
            return Err("staged file sha256 mismatch".into());
        }
        self.check_name()
    }
}

fn usize_to_json(value: usize) -> JsonValue {
    i64::try_from(value)
        .map(JsonValue::Int)
        .unwrap_or_else(|_| JsonValue::String(value.to_string()))
}
