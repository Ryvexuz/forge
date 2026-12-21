//! Safe import validation and optional staging for generated asset artifacts.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use agent_api::asset_gen::adapters::MAX_RESPONSE_BYTES;
use agent_api::asset_gen::{AssetGenArtifact, AssetGenArtifactKind, AssetGenJobId, sha256_hex};
use foundation::json::JsonValue;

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
        map.insert("asset_uri".into(), JsonValue::String(self.asset_uri.clone()));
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
                write!(f, "failed staging artifact at '{}': {message}", path.display())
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

        let meta = fs::symlink_metadata(path).map_err(|err| reject(err.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(reject("saved artifact must not be a symlink".to_owned()));
        }
        if !meta.is_file() {
            return Err(reject("saved artifact is not a regular file".to_owned()));
        }
        let canon_root =
            fs::canonicalize(source_root).map_err(|err| ArtifactImportError::InvalidSource {
                path: source_root.to_owned(),
                reason: format!("source root is not accessible: {err}"),
            })?;
        let canon_path = fs::canonicalize(path).map_err(|err| reject(err.to_string()))?;
        if !canon_path.starts_with(&canon_root) {
            return Err(reject(format!(
                "saved artifact is outside source root '{}'",
                canon_root.display()
            )));
        }

        let limit = MAX_SAVED_ARTIFACT_BYTES as u64;
        if meta.len() > limit {
            return Err(reject(format!(
                "saved artifact is {} bytes, above the {MAX_SAVED_ARTIFACT_BYTES}-byte limit",
                meta.len()
            )));
        }
        let file = fs::File::open(&canon_path).map_err(|err| reject(err.to_string()))?;
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| reject(err.to_string()))?;
        if bytes.len() > MAX_SAVED_ARTIFACT_BYTES {
            return Err(reject(format!(
                "saved artifact grew above the {MAX_SAVED_ARTIFACT_BYTES}-byte limit while reading"
            )));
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
        Self::validate_compatibility(artifact.kind, target)?;
        let safe_filename = Self::sanitize_filename(&artifact.filename)?;

        let actual_sha256 = sha256_hex(&artifact.bytes);
        if !artifact.sha256_hex.is_empty() && artifact.sha256_hex != actual_sha256 {
            return Err(ArtifactImportError::HashMismatch {
                expected: artifact.sha256_hex.clone(),
                actual: actual_sha256,
            });
        }

        let saved_path = match staging_dir {
            Some(root) => Some(stage_artifact_bytes(
                root,
                target,
                &safe_filename,
                &artifact.bytes,
            )?),
            None => None,
        };

        Ok(AssetImportRecord {
            artifact_id: artifact.id.clone(),
            job_id: job_id.clone(),
            target,
            asset_uri: Self::asset_uri(target, &safe_filename),
            saved_path,
            kind: artifact.kind,
            sha256_hex: actual_sha256,
            byte_len: artifact.bytes.len(),
        })
    }
}

fn stage_artifact_bytes(
    root: &Path,
    target: StudioImportTarget,
    safe_filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, ArtifactImportError> {
    let target_dir = root.join(target.as_str());
    ensure_not_symlink(&target_dir, "staging target directory must not be a symlink")?;

    fs::create_dir_all(&target_dir).map_err(|err| staging_io(&target_dir, err))?;

    let canon_root = fs::canonicalize(root).map_err(|err| staging_io(root, err))?;
    let canon_target = fs::canonicalize(&target_dir).map_err(|err| staging_io(&target_dir, err))?;
    if !canon_target.starts_with(&canon_root) {
        return Err(ArtifactImportError::StagingIo {
            path: target_dir,
            message: "staging target directory escapes staging root".to_owned(),
        });
    }

    let dest = target_dir.join(safe_filename);
    if dest.parent() != Some(target_dir.as_path()) {
        return Err(ArtifactImportError::StagingIo {
            path: dest,
            message: "destination path escapes staging target directory".to_owned(),
        });
    }
    let canon_dest_candidate = canon_target.join(safe_filename);
    if !canon_dest_candidate.starts_with(&canon_root) {
        return Err(ArtifactImportError::StagingIo {
            path: dest,
            message: "destination path escapes staging root".to_owned(),
        });
    }

    match fs::symlink_metadata(&dest) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ArtifactImportError::StagingIo {
                    path: dest,
                    message: "destination path must not be a symlink".to_owned(),
                });
            }
            if meta.file_type().is_dir() {
                return Err(ArtifactImportError::StagingIo {
                    path: dest,
                    message: "destination path is a directory".to_owned(),
                });
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(staging_io(&dest, err)),
    }

    fs::write(&dest, bytes).map_err(|err| staging_io(&dest, err))?;
    Ok(dest)
}

fn ensure_not_symlink(path: &Path, message: &str) -> Result<(), ArtifactImportError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ArtifactImportError::StagingIo {
            path: path.to_owned(),
            message: message.to_owned(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(staging_io(path, err)),
    }
}

fn staging_io(path: &Path, err: io::Error) -> ArtifactImportError {
    ArtifactImportError::StagingIo {
        path: path.to_owned(),
        message: err.to_string(),
    }
}

fn usize_to_json(value: usize) -> JsonValue {
    i64::try_from(value)
        .map(JsonValue::Int)
        .unwrap_or_else(|_| JsonValue::String(value.to_string()))
}
