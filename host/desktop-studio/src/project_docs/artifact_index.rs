//! Fail-closed persistence for the project's artifact index
//! (`StudioSessionData::studio_docs` key `"artifact_index"`).
//!
//! The index lists files that belong to a project. Each [`ArtifactRecord`]
//! holds a URI, the file's SHA-256 and size, and its path relative to the
//! project folder. Paths are stored with forward slashes and only use names
//! valid on both Linux and Windows, so a project folder can be moved.
//!
//! The live index is the project's own `"artifact_index"` document, read with
//! [`DesktopStudioApp::artifact_index`] and staged for the next save with
//! [`DesktopStudioApp::set_artifact_index`]. The document contract matches the
//! sibling modules: [`capture`], [`prepare`], [`install`] and [`reset`].
//!
//! None of those touch the indexed files, so a missing or changed file never
//! stops a project from opening. [`DesktopStudioApp::open_project_checked`]
//! opens a project and reports such files, and
//! [`DesktopStudioApp::check_project_artifacts`] checks the open project again.

use foundation::path::Canonical as _;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::native::{resolve_under_root, validate_relative_path};
use foundation::sha256::sha256_reader;

use crate::DesktopStudioApp;
use crate::agent_studio_tools::access::FilePolicy;
use crate::project_docs::portable;

/// Canonical key for the artifact index in `StudioSessionData::studio_docs`.
pub const DOC_KEY: &str = "artifact_index";

/// Self-identifying format tag stored inside the canonical JSON envelope.
pub const FORMAT_TAG: &str = "broadsword.artifact_index";

/// Supported schema version for `"artifact_index"` project documents.
pub const FORMAT_VERSION: u64 = 1;

/// Maximum accepted payload size (2 MiB, below `session::MAX_DOCS_BYTES`).
pub const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

/// Maximum number of records in one index.
pub const MAX_RECORDS: usize = 8192;

/// Maximum length of a record's URI or path.
pub const MAX_STRING_BYTES: usize = 1024;

const MAX_JSON_DEPTH: usize = 8;
const ROOT_KEYS: &[&str] = &["artifacts", "format", "version"];
const RECORD_KEYS: &[&str] = &["bytes", "path", "sha256", "uri"];

const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// One indexed project file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactRecord {
    uri: String,
    path: String,
    sha256: String,
    bytes: u64,
}

impl ArtifactRecord {
    /// Validates the fields and normalizes `path` (see [`normalize_path`]).
    /// `sha256` must be 64 lowercase hex digits.
    pub fn new(uri: &str, path: &str, sha256: &str, bytes: u64) -> Result<Self, String> {
        if uri.trim().is_empty()
            || uri.len() > MAX_STRING_BYTES
            || uri.chars().any(char::is_control)
        {
            return Err(format!(
                "artifact URI {uri:?} must be 1..={MAX_STRING_BYTES} bytes without control characters"
            ));
        }
        if sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(format!(
                "artifact '{uri}' SHA-256 must be 64 lowercase hex digits"
            ));
        }
        if i64::try_from(bytes).is_err() {
            return Err(format!("artifact '{uri}' size {bytes} is out of range"));
        }
        Ok(Self {
            uri: uri.to_owned(),
            path: normalize_path(path)?,
            sha256: sha256.to_owned(),
            bytes,
        })
    }

    #[must_use]
    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// Path relative to the project folder, with forward slashes.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// Converts a project-relative path to its stored form: forward slashes, no
/// empty or `.` segments. Rejects absolute paths, drive prefixes, `..`, and
/// names Windows cannot hold.
pub fn normalize_path(raw: &str) -> Result<String, String> {
    let invalid = |reason: &str| format!("invalid artifact path {raw:?}: {reason}");
    validate_relative_path(DOC_KEY, raw).map_err(|e| e.to_string())?;
    let mut segments = Vec::new();
    for segment in raw.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        {
            return Err(invalid("contains a character Windows does not allow"));
        }
        if segment.ends_with(['.', ' ']) {
            return Err(invalid("a name ends with a dot or space"));
        }
        let stem = segment.split('.').next().unwrap_or(segment).trim_end();
        if WINDOWS_RESERVED_NAMES
            .iter()
            .any(|name| name.eq_ignore_ascii_case(stem))
        {
            return Err(invalid("contains a reserved Windows device name"));
        }
        segments.push(segment);
    }
    let path = segments.join("/");
    if path.len() > MAX_STRING_BYTES {
        return Err(invalid("too long"));
    }
    Ok(path)
}

/// Artifact records with lookup by URI, path and content hash.
///
/// URIs and paths are unique. Several records may share a content hash.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtifactIndex {
    records: BTreeMap<String, ArtifactRecord>,
    uri_by_path: BTreeMap<String, String>,
    uris_by_sha256: BTreeMap<String, BTreeSet<String>>,
}

impl ArtifactIndex {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Every record, in URI order.
    pub fn records(&self) -> impl Iterator<Item = &ArtifactRecord> {
        self.records.values()
    }

    #[must_use]
    pub fn by_uri(&self, uri: &str) -> Option<&ArtifactRecord> {
        self.records.get(uri)
    }

    /// Looks up a project-relative path written with either slash.
    #[must_use]
    pub fn by_path(&self, path: &str) -> Option<&ArtifactRecord> {
        let path = normalize_path(path).ok()?;
        self.records.get(self.uri_by_path.get(&path)?)
    }

    /// Records whose content has this SHA-256, in URI order.
    pub fn by_sha256(&self, sha256: &str) -> impl Iterator<Item = &ArtifactRecord> {
        self.uris_by_sha256
            .get(sha256)
            .into_iter()
            .flatten()
            .filter_map(|uri| self.records.get(uri))
    }

    /// Adds a record, replacing and returning the one with the same URI.
    /// Refuses a path that another URI already holds.
    pub fn insert(&mut self, record: ArtifactRecord) -> Result<Option<ArtifactRecord>, String> {
        if let Some(owner) = self.uri_by_path.get(&record.path)
            && *owner != record.uri
        {
            return Err(format!(
                "artifact path '{}' is already indexed as '{owner}'",
                record.path
            ));
        }
        if !self.records.contains_key(&record.uri) && self.records.len() >= MAX_RECORDS {
            return Err(format!("artifact index is full ({MAX_RECORDS} records)"));
        }
        let replaced = self.remove(&record.uri);
        self.uri_by_path
            .insert(record.path.clone(), record.uri.clone());
        self.uris_by_sha256
            .entry(record.sha256.clone())
            .or_default()
            .insert(record.uri.clone());
        self.records.insert(record.uri.clone(), record);
        Ok(replaced)
    }

    /// Hashes the file at `path` under `project_root` and indexes it as `uri`.
    pub fn insert_file(
        &mut self,
        project_root: &Path,
        uri: &str,
        path: &str,
    ) -> Result<Option<ArtifactRecord>, String> {
        let path = normalize_path(path)?;
        let root = real_root(project_root)?;
        match read_file(&root, &path, None) {
            FileState::Present { bytes, sha256 } => {
                self.insert(ArtifactRecord::new(uri, &path, &sha256, bytes)?)
            }
            FileState::Missing => Err(format!("artifact file '{path}' does not exist")),
            FileState::Unreadable(reason) => {
                Err(format!("artifact file '{path}' cannot be read: {reason}"))
            }
        }
    }

    pub fn remove(&mut self, uri: &str) -> Option<ArtifactRecord> {
        let record = self.records.remove(uri)?;
        self.uri_by_path.remove(&record.path);
        if let Some(uris) = self.uris_by_sha256.get_mut(&record.sha256) {
            uris.remove(uri);
            if uris.is_empty() {
                self.uris_by_sha256.remove(&record.sha256);
            }
        }
        Some(record)
    }

    /// Hashes every indexed file under `project_root` and reports the ones
    /// that are missing, changed or unreadable. Reads only.
    pub fn verify(&self, project_root: &Path) -> Result<ArtifactReport, String> {
        self.verify_with_policy(project_root, None)
    }

    /// Check every incoming path before adopting the project. Going through
    /// a link is forbidden even when its target is below the project root.
    pub(crate) fn check_paths(&self, folder: &Path, policy: &FilePolicy) -> Result<(), String> {
        policy.check_folder(folder)?;
        for record in self.records() {
            policy.check(&folder.join(record.path()))?;
        }
        Ok(())
    }

    fn verify_with_policy(
        &self,
        project_root: &Path,
        policy: Option<&FilePolicy>,
    ) -> Result<ArtifactReport, String> {
        let mut report = ArtifactReport::default();
        if self.is_empty() {
            return Ok(report);
        }
        if let Some(policy) = policy {
            policy.check_folder(project_root)?;
        }
        let root = real_root(project_root)?;
        for record in self.records() {
            if let Some(policy) = policy {
                policy.check(&root.join(record.path()))?;
            }
            let problem = match read_file(&root, &record.path, policy) {
                FileState::Present { bytes, sha256 }
                    if bytes == record.bytes && sha256 == record.sha256 =>
                {
                    report.intact += 1;
                    continue;
                }
                FileState::Present { bytes, sha256 } => ArtifactProblem::Changed { bytes, sha256 },
                FileState::Missing => ArtifactProblem::Missing,
                FileState::Unreadable(reason) => ArtifactProblem::Unreadable(reason),
            };
            report.issues.push(ArtifactIssue {
                record: record.clone(),
                problem,
            });
        }
        Ok(report)
    }
}

/// What is wrong with an indexed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactProblem {
    Missing,
    /// The content differs from the record. Holds what is on disk now.
    Changed {
        bytes: u64,
        sha256: String,
    },
    /// Present but not checked: not a regular file, no permission, or a link
    /// that leaves the project folder.
    Unreadable(String),
}

/// An indexed file that failed verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactIssue {
    pub record: ArtifactRecord,
    pub problem: ArtifactProblem,
}

impl fmt::Display for ArtifactIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = &self.record.path;
        match &self.problem {
            ArtifactProblem::Missing => write!(f, "{path} is missing"),
            ArtifactProblem::Changed { .. } => write!(f, "{path} has changed"),
            ArtifactProblem::Unreadable(reason) => write!(f, "{path} cannot be read: {reason}"),
        }
    }
}

/// Result of checking an index against the files on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtifactReport {
    /// Files whose size and hash match their record.
    pub intact: usize,
    /// Files that do not, in URI order.
    pub issues: Vec<ArtifactIssue>,
}

impl ArtifactReport {
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty()
    }
}

impl fmt::Display for ArtifactReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (mut missing, mut changed, mut unreadable) = (0, 0, 0);
        for issue in &self.issues {
            match issue.problem {
                ArtifactProblem::Missing => missing += 1,
                ArtifactProblem::Changed { .. } => changed += 1,
                ArtifactProblem::Unreadable(_) => unreadable += 1,
            }
        }
        write!(
            f,
            "artifacts: {} intact, {missing} missing, {changed} changed, {unreadable} unreadable",
            self.intact
        )
    }
}

enum FileState {
    Present { bytes: u64, sha256: String },
    Missing,
    Unreadable(String),
}

/// Resolves links in the project folder's own path, so that only links inside
/// the project count as leaving it.
fn real_root(project_root: &Path) -> Result<PathBuf, String> {
    project_root
        .canonical()
        .map_err(|e| format!("project folder {}: {e}", project_root.display()))
}

fn read_file(root: &Path, path: &str, policy: Option<&FilePolicy>) -> FileState {
    let io_state = |error: std::io::Error| match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => FileState::Missing,
        _ => FileState::Unreadable(error.to_string()),
    };
    let file_path = match resolve_under_root(root, DOC_KEY, path) {
        Ok(file_path) => file_path,
        Err(error) => return FileState::Unreadable(error.to_string()),
    };
    if let Some(policy) = policy
        && let Err(error) = policy.check(&file_path)
    {
        return FileState::Unreadable(error);
    }
    // Checked before opening: opening a pipe would block.
    match fs::metadata(&file_path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return FileState::Unreadable("not a regular file".into()),
        Err(error) => return io_state(error),
    }
    match File::open(&file_path).and_then(|mut file| sha256_reader(&mut file)) {
        Ok((bytes, sha256)) => FileState::Present { bytes, sha256 },
        Err(error) => io_state(error),
    }
}

/// A validated index and its canonical payload, ready to install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedArtifactIndex {
    index: ArtifactIndex,
    payload: String,
}

impl PreparedArtifactIndex {
    #[must_use]
    pub fn index(&self) -> &ArtifactIndex {
        &self.index
    }
}

/// Captures the project's index as canonical JSON, or `Ok(None)` when it has
/// no records.
pub fn capture(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    let Some(text) = app.project_doc(DOC_KEY) else {
        return Ok(None);
    };
    let prepared = prepare(&text)?;
    Ok((!prepared.index.is_empty()).then_some(prepared.payload))
}

/// Pure, fail-closed parse and validation of an `"artifact_index"` payload.
/// Does not look at the indexed files.
pub fn prepare(payload: &str) -> Result<PreparedArtifactIndex, String> {
    if payload.is_empty() {
        return Err("artifact_index payload is empty".into());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "artifact_index payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            payload.len()
        ));
    }
    let root = parse_json_with_options(
        payload,
        JsonOptions::strict(MAX_PAYLOAD_BYTES, MAX_JSON_DEPTH),
    )
    .map_err(|e| format!("malformed artifact_index JSON: {e}"))?;
    let root = require_exact_object(&root, ROOT_KEYS, "root")?;

    let format = require_str(root, "format")?;
    if format != FORMAT_TAG {
        return Err(format!(
            "unsupported artifact_index format `{format}` (expected `{FORMAT_TAG}`)"
        ));
    }
    let version = require_u64(root, "version")?;
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported artifact_index version {version} (expected {FORMAT_VERSION})"
        ));
    }
    let Some(JsonValue::Array(items)) = root.get("artifacts") else {
        return Err("artifact_index `artifacts` must be an array".into());
    };

    let mut index = ArtifactIndex::new();
    for item in items {
        let item = require_exact_object(item, RECORD_KEYS, "record")?;
        let path = require_str(item, "path")?;
        let record = ArtifactRecord::new(
            require_str(item, "uri")?,
            path,
            require_str(item, "sha256")?,
            require_u64(item, "bytes")?,
        )?;
        if record.path != path {
            return Err(format!(
                "artifact_index path {path:?} is not in portable form ('{}')",
                record.path
            ));
        }
        if let Some(repeated) = index.insert(record)? {
            return Err(format!("artifact_index repeats URI '{}'", repeated.uri));
        }
    }
    let payload = encode(&index)?;
    Ok(PreparedArtifactIndex { index, payload })
}

/// Makes a validated index the project's index. Fails only when the project's
/// other documents leave no room for it.
pub fn install(app: &mut DesktopStudioApp, prepared: PreparedArtifactIndex) -> Result<(), String> {
    if prepared.index.is_empty() {
        reset(app);
        return Ok(());
    }
    app.set_project_doc(DOC_KEY, prepared.payload)
}

/// Empties the project's index.
pub fn reset(app: &mut DesktopStudioApp) {
    app.remove_project_doc(DOC_KEY);
}

pub(crate) fn encode(index: &ArtifactIndex) -> Result<String, String> {
    let artifacts = index
        .records()
        .map(|record| {
            let bytes = i64::try_from(record.bytes)
                .map_err(|_| format!("artifact '{}' size is out of range", record.uri))?;
            Ok(JsonValue::Object(BTreeMap::from([
                ("uri".to_owned(), JsonValue::String(record.uri.clone())),
                ("path".to_owned(), JsonValue::String(record.path.clone())),
                (
                    "sha256".to_owned(),
                    JsonValue::String(record.sha256.clone()),
                ),
                ("bytes".to_owned(), JsonValue::Int(bytes)),
            ])))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let root = JsonValue::Object(BTreeMap::from([
        (
            "format".to_owned(),
            JsonValue::String(FORMAT_TAG.to_owned()),
        ),
        ("version".to_owned(), JsonValue::Int(FORMAT_VERSION as i64)),
        ("artifacts".to_owned(), JsonValue::Array(artifacts)),
    ]));
    let encoded = to_json_canonical(&root)
        .map_err(|e| format!("failed to encode artifact_index document: {e}"))?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "encoded artifact_index document ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(encoded)
}

fn require_exact_object<'a>(
    value: &'a JsonValue,
    expected_keys: &[&str],
    what: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let map = value
        .as_object()
        .ok_or_else(|| format!("artifact_index {what} must be a JSON object"))?;
    if let Some(key) = expected_keys.iter().find(|key| !map.contains_key(**key)) {
        return Err(format!("artifact_index {what} is missing field `{key}`"));
    }
    if let Some(key) = map
        .keys()
        .find(|key| !expected_keys.contains(&key.as_str()))
    {
        return Err(format!("artifact_index {what} has unknown field `{key}`"));
    }
    Ok(map)
}

fn require_str<'a>(map: &'a BTreeMap<String, JsonValue>, key: &str) -> Result<&'a str, String> {
    map.get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("artifact_index `{key}` must be a string"))
}

fn require_u64(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, String> {
    map.get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("artifact_index `{key}` must be a non-negative integer"))
}

impl DesktopStudioApp {
    /// The project's artifact index. Empty for projects without one.
    pub fn artifact_index(&self) -> Result<ArtifactIndex, String> {
        match self.project_doc(DOC_KEY) {
            Some(text) => Ok(prepare(&text)?.index),
            None => Ok(ArtifactIndex::new()),
        }
    }

    /// Stages `index` for the next project save. An empty index removes the
    /// document.
    pub fn set_artifact_index(&mut self, index: ArtifactIndex) -> Result<(), String> {
        let payload = encode(&index)?;
        install(self, PreparedArtifactIndex { index, payload })
    }

    /// Checks indexed files against the open project's folder.
    pub fn check_project_artifacts(&self) -> Result<ArtifactReport, String> {
        let index = self.artifact_index()?;
        if index.is_empty() {
            return Ok(ArtifactReport::default());
        }
        let project = self
            .project_path()
            .ok_or("save the project before checking its artifacts")?;
        let folder = project
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        index.verify_with_policy(folder, self.session_files.policy.as_ref())
    }

    /// Opens a project as [`Self::open_project`] does, then reports indexed
    /// files that are missing or changed. The project stays open either way,
    /// and the status line shows the counts when something is wrong.
    pub fn open_project_checked(&mut self, path: &Path) -> Result<ArtifactReport, String> {
        self.open_project_with_report(path)?.artifacts
    }

    /// Bound clips whose file is not one of the portable copies beside the
    /// project.
    fn external_media_links(&self) -> usize {
        let bound = self
            .media_import
            .bindings(&self.workspace.interactive.media.clips);
        let folder = self
            .project_path()
            .and_then(|path| portable::sources::project_folder(&path));
        let index = self.artifact_index().unwrap_or_default();
        bound
            .values()
            .filter(|footage| {
                folder.as_deref().is_none_or(|folder| {
                    portable::sources::stored_form(&index, folder, &footage.path).is_none()
                })
            })
            .count()
    }

    /// File checks are advisory. Keep a successful open or save distinct from
    /// an unresolved dependency, and hash the index only once per operation.
    pub(crate) fn report_project_dependencies(&mut self) -> Result<ArtifactReport, String> {
        let report = self.check_project_artifacts();
        match &report {
            Ok(report) => {
                if let Some(first) = report.issues.first() {
                    self.mode_status.push_str(&format!(". {report}. {first}"));
                }
            }
            Err(error) => self
                .mode_status
                .push_str(&format!(". Could not verify artifacts. {error}")),
        }
        // A restored clip path is a reference, not permission to open it.
        // Leave availability and decoding to the explicit footage check.
        let external = self.external_media_links();
        if external > 0 {
            self.mode_status.push_str(&format!(
                ". {external} external media {} not copied or verified. Check for offline files before moving the project.",
                if external == 1 { "link was" } else { "links were" }
            ));
        }
        report
    }
}
