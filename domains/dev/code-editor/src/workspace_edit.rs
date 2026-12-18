//! Transactional application of LSP `WorkspaceEdit` results (for example `textDocument/rename`)
//! onto files on disk.
//!
//! [`parse_workspace_edit`] validates the JSON shape and confines every target to the workspace
//! root. [`apply_workspace_edit_to_disk`] then reads every target, checks document versions
//! against an [`LspSession`], converts positions under the negotiated [`PositionEncoding`],
//! rejects overlapping or out-of-bounds ranges and computes every new file content in memory
//! before touching the disk. Only after all files validate does it stage sibling temp files
//! (`create_new`) and rename them over the originals. Any failure before the commit phase leaves
//! every file untouched and removes every staged temp file.

use crate::buffer::TextBuffer;
use crate::digest::sha256_hex;
use crate::error::EditorError;
use crate::json::JsonValue;
use crate::session::{LspRange, LspSession, decode_file_uri, lsp_pos_to_buffer};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Caps applied while parsing and applying a [`ParsedWorkspaceEdit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceEditLimits {
    /// Maximum number of distinct files one edit may touch.
    pub max_files: usize,
    /// Maximum number of text edits summed over all files.
    pub max_edits: usize,
    /// Maximum size of each target file, both before and after the edit.
    pub max_file_bytes: usize,
}

impl Default for WorkspaceEditLimits {
    fn default() -> Self {
        Self {
            max_files: 256,
            max_edits: 16_384,
            max_file_bytes: 16 * 1024 * 1024,
        }
    }
}

/// One `TextEdit` (or `AnnotatedTextEdit`) in LSP coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTextEdit {
    pub range: LspRange,
    pub new_text: String,
}

/// All edits targeting one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTextEdits {
    /// URI exactly as the server sent it.
    pub uri: String,
    /// Absolute path inside the canonical workspace root.
    pub path: PathBuf,
    /// Document version the server expects (`documentChanges` only); `None` when unversioned.
    pub version: Option<i64>,
    /// Edits in the order the server sent them.
    pub edits: Vec<ParsedTextEdit>,
}

/// A validated `WorkspaceEdit` whose targets all lie inside `root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWorkspaceEdit {
    /// Canonical workspace root.
    pub root: PathBuf,
    /// Target files in first-seen order.
    pub files: Vec<FileTextEdits>,
}

impl ParsedWorkspaceEdit {
    pub fn total_edits(&self) -> usize {
        self.files.iter().map(|f| f.edits.len()).sum()
    }
}

/// Per-file outcome of a committed edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEditReport {
    pub path: PathBuf,
    pub edits_applied: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub sha256_before: String,
    pub sha256_after: String,
}

/// Outcome of [`apply_workspace_edit_to_disk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceEditReport {
    pub files: Vec<FileEditReport>,
    pub total_edits: usize,
}

/// Parses an LSP `WorkspaceEdit` (`changes` or versioned `documentChanges`).
///
/// `documentChanges` takes precedence over `changes` when both are present, as the LSP
/// specification requires. Resource operations (`create`, `rename`, `delete`) are rejected.
/// A `null` result (no change) parses to an edit with no files.
///
/// Every target must be an existing regular file strictly inside the canonicalized `root`,
/// reached without `..` components or symbolic links. (Interior `.` segments are dropped by
/// [`Path::components`] and therefore harmless.) On Windows, a `file:///C:/...` URI is compared
/// against the canonical root with its `\\?\` verbatim prefix removed and the drive letter
/// case-folded, so URIs naming the workspace in the ordinary `C:/` form are accepted.
/// A `"documentChanges": null` member is treated as absent.
pub fn parse_workspace_edit(
    result: &JsonValue,
    root: &Path,
    limits: &WorkspaceEditLimits,
) -> Result<ParsedWorkspaceEdit, EditorError> {
    let root = fs::canonicalize(root).map_err(|e| {
        EditorError::IoError(format!(
            "cannot canonicalize workspace root '{}': {e}",
            root.display()
        ))
    })?;
    if !fs::metadata(&root)?.is_dir() {
        return Err(EditorError::ProtocolError(format!(
            "workspace root '{}' is not a directory",
            root.display()
        )));
    }

    let mut files: Vec<FileTextEdits> = Vec::new();
    let mut total_edits = 0usize;

    let obj = match result {
        JsonValue::Null => return Ok(ParsedWorkspaceEdit { root, files }),
        JsonValue::Object(obj) => obj,
        _ => {
            return Err(EditorError::ProtocolError(
                "WorkspaceEdit must be an object or null".into(),
            ));
        }
    };

    if let Some(doc_changes) = obj
        .get("documentChanges")
        .filter(|v| !matches!(v, JsonValue::Null))
    {
        let arr = doc_changes.as_array().ok_or_else(|| {
            EditorError::ProtocolError("WorkspaceEdit.documentChanges must be an array".into())
        })?;
        for change in arr {
            if let Some(kind) = change.get("kind") {
                return Err(EditorError::UnsupportedCase(format!(
                    "resource operation {kind:?} in WorkspaceEdit is not supported"
                )));
            }
            let text_doc = change.get("textDocument").ok_or_else(|| {
                EditorError::ProtocolError("TextDocumentEdit missing textDocument".into())
            })?;
            let uri = text_doc
                .get("uri")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| {
                    EditorError::ProtocolError("TextDocumentEdit.textDocument missing uri".into())
                })?;
            let version = match text_doc.get("version") {
                None | Some(JsonValue::Null) => None,
                Some(v) => Some(v.as_i64().ok_or_else(|| {
                    EditorError::ProtocolError(format!(
                        "TextDocumentEdit version for '{uri}' must be an integer or null"
                    ))
                })?),
            };
            let edits_val = change.get("edits").ok_or_else(|| {
                EditorError::ProtocolError(format!("TextDocumentEdit for '{uri}' missing edits"))
            })?;
            add_file_edits(
                &mut files,
                &mut total_edits,
                uri,
                version,
                edits_val,
                &root,
                limits,
            )?;
        }
    } else if let Some(changes) = obj.get("changes") {
        let map = changes.as_object().ok_or_else(|| {
            EditorError::ProtocolError("WorkspaceEdit.changes must be an object".into())
        })?;
        for (uri, edits_val) in map {
            add_file_edits(
                &mut files,
                &mut total_edits,
                uri,
                None,
                edits_val,
                &root,
                limits,
            )?;
        }
    }

    Ok(ParsedWorkspaceEdit { root, files })
}

fn add_file_edits(
    files: &mut Vec<FileTextEdits>,
    total_edits: &mut usize,
    uri: &str,
    version: Option<i64>,
    edits_val: &JsonValue,
    root: &Path,
    limits: &WorkspaceEditLimits,
) -> Result<(), EditorError> {
    let arr = edits_val
        .as_array()
        .ok_or_else(|| EditorError::ProtocolError(format!("edits for '{uri}' must be an array")))?;
    *total_edits = total_edits.saturating_add(arr.len());
    if *total_edits > limits.max_edits {
        return Err(EditorError::BudgetExceeded(format!(
            "WorkspaceEdit has more than {} text edits",
            limits.max_edits
        )));
    }
    let mut edits = Vec::with_capacity(arr.len());
    for e in arr {
        if e.get("insertTextFormat").is_some() || e.get("snippet").is_some() {
            return Err(EditorError::UnsupportedCase(format!(
                "snippet text edit for '{uri}' is not supported"
            )));
        }
        let range = LspRange::from_json(e.get("range").ok_or_else(|| {
            EditorError::ProtocolError(format!("text edit for '{uri}' missing range"))
        })?)?;
        let new_text = e
            .get("newText")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                EditorError::ProtocolError(format!("text edit for '{uri}' missing newText"))
            })?
            .to_string();
        edits.push(ParsedTextEdit { range, new_text });
    }

    let path = resolve_workspace_path(uri, root)?;
    if let Some(existing) = files.iter_mut().find(|f| f.path == path) {
        if existing.version != version {
            return Err(EditorError::ProtocolError(format!(
                "conflicting versions {:?} and {version:?} for '{uri}'",
                existing.version
            )));
        }
        existing.edits.extend(edits);
        return Ok(());
    }
    if files.len() >= limits.max_files {
        return Err(EditorError::BudgetExceeded(format!(
            "WorkspaceEdit touches more than {} files",
            limits.max_files
        )));
    }
    files.push(FileTextEdits {
        uri: uri.to_string(),
        path,
        version,
        edits,
    });
    Ok(())
}

/// Maps a `file://` URI onto an existing regular file strictly inside `root` (canonical),
/// rejecting `..` components and symbolic links at every level below the root.
///
/// The returned path is built from the canonical `root` plus the URI's normal components, so
/// on Windows it keeps the `\\?\` verbatim form that [`fs::canonicalize`] produces.
fn resolve_workspace_path(uri: &str, root: &Path) -> Result<PathBuf, EditorError> {
    let decoded = decode_file_uri(uri)?;
    // Accept `file:///abs` and the `file://localhost/abs` authority form only.
    let decoded = decoded
        .strip_prefix("localhost")
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(decoded.as_str());
    // `file:///C:/dir` decodes to `/C:/dir`; drop the slash before a drive letter on Windows.
    #[cfg(windows)]
    let decoded = match decoded.as_bytes() {
        [b'/', d, b':', ..] if d.is_ascii_alphabetic() => &decoded[1..],
        _ => decoded,
    };
    let path = Path::new(decoded);
    if !path.is_absolute() {
        return Err(EditorError::ProtocolError(format!(
            "file URI '{uri}' does not name an absolute local path"
        )));
    }
    // `fs::canonicalize` yields `\\?\C:\...` on Windows while the URI decodes to `C:/...`;
    // `Prefix::VerbatimDisk` never equals `Prefix::Disk`, so compare normalized copies.
    let cmp_path = comparable_path(path);
    let cmp_root = comparable_path(root);
    let rel = cmp_path.strip_prefix(&cmp_root).map_err(|_| {
        EditorError::ProtocolError(format!(
            "'{uri}' lies outside workspace root '{}'",
            root.display()
        ))
    })?;
    let mut cur = root.to_path_buf();
    let mut depth = 0usize;
    for comp in rel.components() {
        match comp {
            Component::Normal(name) => {
                cur.push(name);
                depth += 1;
                let meta = fs::symlink_metadata(&cur).map_err(|e| {
                    EditorError::IoError(format!("cannot stat '{}': {e}", cur.display()))
                })?;
                if meta.file_type().is_symlink() {
                    return Err(EditorError::ProtocolError(format!(
                        "'{uri}' traverses symbolic link '{}'",
                        cur.display()
                    )));
                }
            }
            _ => {
                return Err(EditorError::ProtocolError(format!(
                    "'{uri}' contains a non-normal path component (escape attempt)"
                )));
            }
        }
    }
    if depth == 0 {
        return Err(EditorError::ProtocolError(format!(
            "'{uri}' names the workspace root itself"
        )));
    }
    if !fs::symlink_metadata(&cur)?.is_file() {
        return Err(EditorError::ProtocolError(format!(
            "'{}' is not a regular file",
            cur.display()
        )));
    }
    let canonical = fs::canonicalize(&cur)?;
    if canonical != cur || !canonical.starts_with(root) {
        return Err(EditorError::ProtocolError(format!(
            "'{uri}' does not resolve inside workspace root '{}'",
            root.display()
        )));
    }
    Ok(cur)
}

/// Windows: `root`/`path` with any `\\?\` verbatim prefix removed and the drive letter
/// upper-cased. Elsewhere: unchanged.
#[cfg(windows)]
fn comparable_path(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(s) => PathBuf::from(normalize_windows_path_str(s)),
        None => path.to_path_buf(),
    }
}

#[cfg(not(windows))]
fn comparable_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Rewrites a Windows path string into its ordinary (non-verbatim) form for comparison:
/// `\\?\UNC\srv\share` becomes `\\srv\share`, `\\?\C:\x` becomes `C:\x`, and a leading
/// drive letter is upper-cased. Other strings (including `\\?\Volume{..}` roots, which no
/// `file:` URI can name) are returned unchanged.
#[cfg(any(windows, test))]
fn normalize_windows_path_str(s: &str) -> String {
    let mut out = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\")
        && matches!(rest.as_bytes(), [d, b':', ..] if d.is_ascii_alphabetic())
    {
        rest.to_string()
    } else {
        s.to_string()
    };
    if let [d, b':', ..] = out.as_bytes()
        && d.is_ascii_alphabetic()
    {
        out[..1].make_ascii_uppercase();
    }
    out
}

struct PreparedFile {
    path: PathBuf,
    original: Vec<u8>,
    updated: Vec<u8>,
    permissions: fs::Permissions,
    edits_applied: usize,
}

/// Applies `edit` transactionally.
///
/// Uses `session`'s negotiated position encoding and, for every file with a server-supplied
/// version, requires that `session` has the document open at exactly that version.
///
/// Phase 1 (no disk writes) re-validates every path, reads each file under
/// `limits.max_file_bytes`, converts and validates every range and builds the new contents.
/// Phase 2 stages one sibling temp file per target whose contents change
/// (unchanged targets are never rewritten) with `create_new` and `fsync`s it. Phase 3
/// confirms no target changed since phase 1 and renames the temp files over the targets.
/// A failure in phases 1–2, or the pre-commit check, leaves every target byte-for-byte
/// unchanged and removes every staged temp file. A rename failure during phase 3 restores the
/// already-committed targets from their in-memory originals before returning the error.
pub fn apply_workspace_edit_to_disk(
    edit: &ParsedWorkspaceEdit,
    session: &LspSession,
    limits: &WorkspaceEditLimits,
) -> Result<WorkspaceEditReport, EditorError> {
    if edit.files.len() > limits.max_files {
        return Err(EditorError::BudgetExceeded(format!(
            "WorkspaceEdit touches {} files, limit {}",
            edit.files.len(),
            limits.max_files
        )));
    }
    if edit.total_edits() > limits.max_edits {
        return Err(EditorError::BudgetExceeded(format!(
            "WorkspaceEdit has {} edits, limit {}",
            edit.total_edits(),
            limits.max_edits
        )));
    }

    // Phase 1: validate everything and compute new contents in memory.
    let mut prepared = Vec::with_capacity(edit.files.len());
    for file in &edit.files {
        prepared.push(prepare_file(file, &edit.root, session, limits)?);
    }

    // Files whose contents do not change (no edits, or edits that reproduce the original bytes)
    // are validated above but never rewritten, so their inode and mtime stay untouched.
    let to_write: Vec<&PreparedFile> = prepared
        .iter()
        .filter(|p| p.updated != p.original)
        .collect();

    // Phase 2: stage sibling temp files.
    let mut staged: Vec<PathBuf> = Vec::with_capacity(to_write.len());
    for p in &to_write {
        match stage_temp(&p.path, &p.updated, &p.permissions) {
            Ok(tmp) => staged.push(tmp),
            Err(e) => {
                remove_all(&staged);
                return Err(e);
            }
        }
    }

    // Pre-commit: nothing may have changed underneath us since phase 1.
    for p in &prepared {
        let current = match read_capped(&p.path, limits.max_file_bytes) {
            Ok(c) => c,
            Err(e) => {
                remove_all(&staged);
                return Err(e);
            }
        };
        if current != p.original {
            remove_all(&staged);
            return Err(EditorError::ProtocolError(format!(
                "'{}' changed on disk while the WorkspaceEdit was being prepared",
                p.path.display()
            )));
        }
    }

    // Phase 3: commit by atomic rename.
    for (idx, (p, tmp)) in to_write.iter().zip(&staged).enumerate() {
        if let Err(e) = fs::rename(tmp, &p.path) {
            remove_all(&staged[idx..]);
            let mut restore_failures = Vec::new();
            for done in &to_write[..idx] {
                let restored =
                    stage_temp(&done.path, &done.original, &done.permissions).and_then(|t| {
                        fs::rename(&t, &done.path).map_err(|e| {
                            let _ = fs::remove_file(&t);
                            EditorError::from(e)
                        })
                    });
                if restored.is_err() {
                    restore_failures.push(done.path.display().to_string());
                }
            }
            return Err(EditorError::IoError(format!(
                "failed to commit '{}': {e}; restore failures: {restore_failures:?}",
                p.path.display()
            )));
        }
    }
    sync_parent_dirs(&prepared);

    let files = prepared
        .iter()
        .map(|p| FileEditReport {
            path: p.path.clone(),
            edits_applied: p.edits_applied,
            bytes_before: p.original.len(),
            bytes_after: p.updated.len(),
            sha256_before: sha256_hex(&p.original),
            sha256_after: sha256_hex(&p.updated),
        })
        .collect();
    Ok(WorkspaceEditReport {
        files,
        total_edits: edit.total_edits(),
    })
}

fn prepare_file(
    file: &FileTextEdits,
    root: &Path,
    session: &LspSession,
    limits: &WorkspaceEditLimits,
) -> Result<PreparedFile, EditorError> {
    // Re-check confinement: the tree may have changed since parsing.
    let path = resolve_workspace_path(&file.uri, root)?;
    if path != file.path {
        return Err(EditorError::ProtocolError(format!(
            "path for '{}' no longer matches parsed path",
            file.uri
        )));
    }

    if let Some(expected) = file.version {
        match session.document_version(&file.uri) {
            Some(cur) if cur == expected => {}
            Some(cur) => {
                return Err(EditorError::ProtocolError(format!(
                    "stale WorkspaceEdit for '{}': edit targets version {expected}, document is at {cur}",
                    file.uri
                )));
            }
            None => {
                return Err(EditorError::ProtocolError(format!(
                    "WorkspaceEdit targets version {expected} of '{}', which is not open",
                    file.uri
                )));
            }
        }
    }

    let permissions = fs::metadata(&path)?.permissions();
    let original = read_capped(&path, limits.max_file_bytes)?;
    let text = std::str::from_utf8(&original).map_err(|e| {
        EditorError::InvalidEncoding(format!("'{}' is not valid UTF-8: {e}", path.display()))
    })?;
    if text.starts_with('\u{FEFF}') {
        return Err(EditorError::UnsupportedCase(format!(
            "'{}' starts with a byte-order mark",
            path.display()
        )));
    }
    let bytes = text.as_bytes();
    if bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| b == b'\r' && bytes.get(i + 1) != Some(&b'\n'))
    {
        // LSP treats a lone CR as a line break; `TextBuffer` does not.
        return Err(EditorError::UnsupportedCase(format!(
            "'{}' contains a lone carriage return line ending",
            path.display()
        )));
    }

    let buf = TextBuffer::from_str(text);
    let enc = session.encoding();
    let mut spans = Vec::with_capacity(file.edits.len());
    for (idx, e) in file.edits.iter().enumerate() {
        let start = lsp_pos_to_buffer(&buf, e.range.start, enc)?;
        let end = lsp_pos_to_buffer(&buf, e.range.end, enc)?;
        for pos in [start, end] {
            if pos > 0 && bytes.get(pos - 1) == Some(&b'\r') && bytes.get(pos) == Some(&b'\n') {
                return Err(EditorError::OutOfBounds {
                    offset: pos,
                    len: bytes.len(),
                });
            }
        }
        if start > end {
            return Err(EditorError::InvalidRange { start, end });
        }
        spans.push((start, end, idx));
    }
    // Stable by start; equal-start edits keep the server's order, as LSP requires.
    spans.sort_by_key(|&(start, _, idx)| (start, idx));
    for w in spans.windows(2) {
        let (_, prev_end, _) = w[0];
        let (next_start, next_end, _) = w[1];
        if prev_end > next_start {
            return Err(EditorError::ProtocolError(format!(
                "overlapping text edits in '{}': [{}, {}) overlaps [{next_start}, {next_end})",
                path.display(),
                w[0].0,
                prev_end
            )));
        }
    }

    let mut updated = Vec::with_capacity(original.len());
    let mut cursor = 0usize;
    for &(start, end, idx) in &spans {
        updated.extend_from_slice(&original[cursor..start]);
        updated.extend_from_slice(file.edits[idx].new_text.as_bytes());
        cursor = end;
    }
    updated.extend_from_slice(&original[cursor..]);
    if updated.len() > limits.max_file_bytes {
        return Err(EditorError::BudgetExceeded(format!(
            "'{}' would grow to {} bytes, limit {}",
            path.display(),
            updated.len(),
            limits.max_file_bytes
        )));
    }

    Ok(PreparedFile {
        path,
        original,
        updated,
        permissions,
        edits_applied: file.edits.len(),
    })
}

fn read_capped(path: &Path, max: usize) -> Result<Vec<u8>, EditorError> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > max as u64 {
        return Err(EditorError::InsertTooLarge {
            bytes: usize::try_from(len).unwrap_or(usize::MAX),
            max,
        });
    }
    let mut out = Vec::with_capacity(len as usize);
    file.take((max as u64).saturating_add(1))
        .read_to_end(&mut out)?;
    if out.len() > max {
        return Err(EditorError::InsertTooLarge {
            bytes: out.len(),
            max,
        });
    }
    Ok(out)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `contents` to a fresh sibling of `target` (`create_new`), `fsync`s it and returns its
/// path. Removes the temp file again if any step after creation fails.
fn stage_temp(
    target: &Path,
    contents: &[u8],
    permissions: &fs::Permissions,
) -> Result<PathBuf, EditorError> {
    let parent = target.parent().ok_or_else(|| {
        EditorError::IoError(format!("'{}' has no parent directory", target.display()))
    })?;
    let name = target
        .file_name()
        .ok_or_else(|| EditorError::IoError(format!("'{}' has no file name", target.display())))?;
    for _ in 0..16 {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut tmp_name = OsString::from(".");
        tmp_name.push(name);
        tmp_name.push(format!(".forge-wsedit-{}-{n}.tmp", std::process::id()));
        let tmp = parent.join(tmp_name);
        let mut f = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        };
        let written = f
            .write_all(contents)
            .and_then(|()| f.set_permissions(permissions.clone()))
            .and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        return Ok(tmp);
    }
    Err(EditorError::IoError(format!(
        "could not allocate a unique temp file next to '{}'",
        target.display()
    )))
}

fn remove_all(paths: &[PathBuf]) {
    for p in paths {
        let _ = fs::remove_file(p);
    }
}

#[cfg(unix)]
fn sync_parent_dirs(prepared: &[PreparedFile]) {
    let dirs: std::collections::BTreeSet<&Path> =
        prepared.iter().filter_map(|p| p.path.parent()).collect();
    for dir in dirs {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
}

#[cfg(not(unix))]
fn sync_parent_dirs(_prepared: &[PreparedFile]) {}

#[cfg(test)]
mod tests {
    use super::normalize_windows_path_str as norm;

    #[test]
    fn windows_verbatim_roots_normalize_to_uri_form() {
        assert_eq!(norm(r"\\?\C:\Users\dev\ws"), r"C:\Users\dev\ws");
        assert_eq!(norm(r"\\?\c:\ws"), r"C:\ws");
        assert_eq!(norm("c:/Users/dev/ws/a.rs"), "C:/Users/dev/ws/a.rs");
        assert_eq!(norm("C:/ws"), "C:/ws");
        assert_eq!(norm(r"\\?\UNC\srv\share\ws"), r"\\srv\share\ws");
        assert_eq!(norm("/home/dev/ws"), "/home/dev/ws");
        assert_eq!(norm(r"\\?\Volume{x}\ws"), r"\\?\Volume{x}\ws");
    }
}
