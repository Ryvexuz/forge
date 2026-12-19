//! Read-only integrity audit, unreferenced-blob garbage collection and snapshot
//! diffing for the on-disk asset store written by [`AssetDb::save_to_dir`].
//!
//! [`verify_store_dir`] checks a store without building an [`AssetDb`]: it validates
//! the manifest header and checksum trailer, then streams every referenced blob
//! through SHA-256 and FNV-1a so payloads never sit in memory. It also reports
//! orphan blobs and stale `.tmp.*` files left by interrupted atomic writes.
//!
//! [`gc_store_unreferenced_blobs`] takes the store lock, repeats the audit, and only
//! deletes unreferenced blobs and `blobs/.tmp.*` files when the manifest and every
//! referenced blob are intact. It never touches `manifest.txt` or the permanent
//! `store.lock.guard` sidecar.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use foundation::hash::{FNV1A64_OFFSET, fnv1a64_update};

use crate::lock::{AdvisoryFileLock, LockPolicy};
use crate::sha256::{Sha256Hasher, sha256_hex};
use crate::store::{
    ensure_not_symlink, io_err, parse_kv_tokens, parse_u64_field, percent_decode, require_field,
    validate_sha256_hex,
};
use crate::{AssetDb, AssetDbError, AssetId, AssetKind, AssetRecord};

// Mirrors the private constants in `store.rs`; the on-disk layout is shared.
const MANIFEST_FILE: &str = "manifest.txt";
const BLOBS_DIR: &str = "blobs";
const STORE_LOCK_FILE: &str = "store.lock";
const STORE_SCHEMA: &str = "bsdb-v1";

/// Prefix of the staging files written by the store's atomic writer
/// (`.tmp.{file_name}.{pid}.{seq}`).
const TEMP_PREFIX: &str = ".tmp.";
const TRAILER_PREFIX: &str = "manifest_sha256=";

/// Result alias for asset-db operations.
pub type AssetDbResult<T> = Result<T, AssetDbError>;

/// Findings of a read-only store audit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoreAuditReport {
    /// Schema header as written in the manifest (`bsdb-v1` for a valid store).
    pub schema: String,
    /// Number of `record` lines in the manifest.
    pub asset_count: usize,
    /// Number of distinct blob digests referenced by the manifest.
    pub referenced_blobs: usize,
    /// Referenced blob digests with no file in `blobs/`, sorted.
    pub missing_blobs: Vec<String>,
    /// Referenced blob digests whose file fails its SHA-256, FNV-1a or length check, sorted.
    pub corrupt_blobs: Vec<String>,
    /// Regular files in `blobs/` that the manifest does not reference, sorted.
    pub orphan_blobs: Vec<String>,
    /// Leftover `.tmp.*` staging files, relative to the store root, sorted.
    pub stale_temp_files: Vec<String>,
    /// SHA-256 of the manifest body excluding its trailer, or of the whole file if
    /// the trailer line cannot be located.
    pub manifest_sha256: String,
    /// Whether the manifest trailer, checksum, header and every line are well formed.
    pub manifest_valid: bool,
    /// Human-readable description of every problem found.
    pub issues: Vec<String>,
}

impl StoreAuditReport {
    /// True when the store is fully consistent and holds no leftover files.
    pub fn is_clean(&self) -> bool {
        self.manifest_valid
            && self.missing_blobs.is_empty()
            && self.corrupt_blobs.is_empty()
            && self.orphan_blobs.is_empty()
            && self.stale_temp_files.is_empty()
            && self.issues.is_empty()
    }
}

/// Files removed by [`gc_store_unreferenced_blobs`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoreGcReport {
    /// Unreferenced blob file names removed from `blobs/`, sorted.
    pub removed_blobs: Vec<String>,
    /// Staging files removed, relative to the store root (`blobs/.tmp.*`), sorted.
    pub removed_temp_files: Vec<String>,
    /// Total size of all removed files.
    pub bytes_reclaimed: u64,
}

/// Difference between two asset database snapshots. See [`AssetDb::diff_against`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssetDiff {
    /// URIs of assets present only in `self`, sorted.
    pub added: Vec<String>,
    /// URIs of assets present only in the baseline, sorted.
    pub removed: Vec<String>,
    /// URIs (as in `self`) of assets present in both whose record changed, sorted.
    pub modified: Vec<String>,
    /// Edge changes as `added <from-uri> -> <to-uri>` or `removed <from-uri> -> <to-uri>`, sorted.
    pub dependency_changes: Vec<String>,
}

impl AssetDiff {
    /// True when the two snapshots hold identical records and dependency edges.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.modified.is_empty()
            && self.dependency_changes.is_empty()
    }
}

/// What the manifest claims about one referenced blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlobExpectation {
    len: u64,
    fnv64: u64,
}

/// Audit result plus the sizes GC needs, gathered in one directory pass.
struct AuditOutcome {
    report: StoreAuditReport,
    /// True when the manifest is valid and every referenced blob is present and intact.
    references_intact: bool,
    orphan_sizes: BTreeMap<String, u64>,
    blob_temp_sizes: BTreeMap<String, u64>,
}

/// Audit the store in `dir` without modifying it or loading payloads into memory.
///
/// Returns `Err` when the store cannot be audited at all: an invalid path, a missing
/// or unreadable store directory or manifest, or a symlinked store directory,
/// manifest or `blobs/` directory. Every other problem is listed in the report.
///
/// The audit takes no lock, so files staged by a concurrent save may appear in
/// `stale_temp_files` or `orphan_blobs`.
pub fn verify_store_dir(dir: &Path) -> AssetDbResult<StoreAuditReport> {
    audit_store(dir).map(|outcome| outcome.report)
}

/// Delete unreferenced blobs and `blobs/.tmp.*` staging files under the store lock.
///
/// Refuses with [`AssetDbError::CorruptStore`] and deletes nothing when the manifest
/// is invalid or any referenced blob is missing or corrupt, since the referenced
/// set cannot then be trusted. Never removes `manifest.txt`, `store.lock.guard`,
/// root-level files or non-regular entries.
pub fn gc_store_unreferenced_blobs(dir: &Path) -> AssetDbResult<StoreGcReport> {
    validate_store_dir_path(dir)?;
    ensure_not_symlink(dir)?;
    let _lock = AdvisoryFileLock::acquire(
        dir.join(STORE_LOCK_FILE),
        "asset-db-store-gc",
        LockPolicy::default(),
    )?;
    let outcome = audit_store(dir)?;
    if !outcome.references_intact {
        return Err(AssetDbError::CorruptStore(format!(
            "refusing to garbage-collect store {}: {}",
            dir.display(),
            outcome.report.issues.join("; ")
        )));
    }

    let blobs_dir = dir.join(BLOBS_DIR);
    let mut report = StoreGcReport::default();
    for (name, size) in &outcome.orphan_sizes {
        if remove_regular_file(&blobs_dir.join(name))? {
            report.removed_blobs.push(name.clone());
            report.bytes_reclaimed += size;
        }
    }
    for (name, size) in &outcome.blob_temp_sizes {
        if remove_regular_file(&blobs_dir.join(name))? {
            report
                .removed_temp_files
                .push(format!("{BLOBS_DIR}/{name}"));
            report.bytes_reclaimed += size;
        }
    }
    Ok(report)
}

/// Remove `path` only if it is still a regular file (not a symlink or directory).
fn remove_regular_file(path: &Path) -> AssetDbResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            fs::remove_file(path).map_err(|e| io_err(path, e))?;
            Ok(true)
        }
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_err(path, e)),
    }
}

fn validate_store_dir_path(dir: &Path) -> AssetDbResult<()> {
    let raw = dir.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return Err(AssetDbError::CorruptStore(
            "invalid store directory path".to_string(),
        ));
    }
    Ok(())
}

fn audit_store(dir: &Path) -> AssetDbResult<AuditOutcome> {
    validate_store_dir_path(dir)?;
    ensure_not_symlink(dir)?;
    let dir_meta = fs::metadata(dir).map_err(|e| io_err(dir, e))?;
    if !dir_meta.is_dir() {
        return Err(AssetDbError::CorruptStore(format!(
            "store path {} is not a directory",
            dir.display()
        )));
    }
    let manifest_path = dir.join(MANIFEST_FILE);
    ensure_not_symlink(&manifest_path)?;
    let blobs_dir = dir.join(BLOBS_DIR);
    let blobs_present = match fs::symlink_metadata(&blobs_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(AssetDbError::CorruptStore(format!(
                "refusing symlink path {}",
                blobs_dir.display()
            )));
        }
        Ok(meta) if meta.is_dir() => true,
        Ok(_) => {
            return Err(AssetDbError::CorruptStore(format!(
                "{} is not a directory",
                blobs_dir.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(io_err(&blobs_dir, e)),
    };

    let manifest_bytes = fs::read(&manifest_path).map_err(|e| io_err(&manifest_path, e))?;
    let mut report = StoreAuditReport::default();
    let parsed = audit_manifest(&manifest_bytes, &mut report);

    let mut outcome = AuditOutcome {
        report,
        references_intact: false,
        orphan_sizes: BTreeMap::new(),
        blob_temp_sizes: BTreeMap::new(),
    };

    // Root-level staging files (an interrupted manifest commit). The permanent
    // `store.lock.guard` sidecar and the live `store.lock` are never flagged.
    let mut root_temps = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| io_err(dir, e))? {
        let entry = entry.map_err(|e| io_err(dir, e))?;
        if let Some(name) = entry.file_name().to_str()
            && name.starts_with(TEMP_PREFIX)
        {
            root_temps.push(name.to_string());
        }
    }

    let mut blob_entries: BTreeMap<String, (u64, bool)> = BTreeMap::new();
    if blobs_present {
        for entry in fs::read_dir(&blobs_dir).map_err(|e| io_err(&blobs_dir, e))? {
            let entry = entry.map_err(|e| io_err(&blobs_dir, e))?;
            let os_name = entry.file_name();
            let Some(name) = os_name.to_str() else {
                outcome.report.issues.push(format!(
                    "blobs/ contains a non-UTF-8 entry name {os_name:?}"
                ));
                continue;
            };
            let meta = fs::symlink_metadata(entry.path()).map_err(|e| io_err(&entry.path(), e))?;
            blob_entries.insert(name.to_string(), (meta.len(), meta.file_type().is_file()));
        }
    }

    let mut blob_temps = Vec::new();
    for (name, &(len, is_file)) in &blob_entries {
        if !name.starts_with(TEMP_PREFIX) {
            continue;
        }
        if is_file {
            outcome.blob_temp_sizes.insert(name.clone(), len);
        } else {
            outcome.report.issues.push(format!(
                "blobs/{name} is a staging name but not a regular file"
            ));
        }
        blob_temps.push(format!("{BLOBS_DIR}/{name}"));
    }

    if let Some(expectations) = parsed {
        audit_referenced_blobs(
            &blobs_dir,
            &blob_entries,
            &expectations,
            &mut outcome.report,
        )?;
        outcome.references_intact = outcome.report.manifest_valid
            && outcome.report.missing_blobs.is_empty()
            && outcome.report.corrupt_blobs.is_empty();

        for (name, &(len, is_file)) in &blob_entries {
            if name.starts_with(TEMP_PREFIX) || expectations.contains_key(name.as_str()) {
                continue;
            }
            if is_file {
                outcome.orphan_sizes.insert(name.clone(), len);
                outcome.report.orphan_blobs.push(name.clone());
                outcome.report.issues.push(format!(
                    "orphan blob blobs/{name} ({len} bytes) is not referenced"
                ));
            } else {
                outcome.report.issues.push(format!(
                    "blobs/{name} is not a regular file and is not referenced"
                ));
            }
        }
    } else {
        outcome.report.issues.push(
            "blob references and orphans were not audited because the manifest is invalid"
                .to_string(),
        );
    }

    let mut stale: Vec<String> = root_temps.into_iter().chain(blob_temps).collect();
    stale.sort();
    for path in &stale {
        outcome
            .report
            .issues
            .push(format!("stale temporary file {path}"));
    }
    outcome.report.stale_temp_files = stale;
    Ok(outcome)
}

/// Validate trailer, checksum, header and every manifest line. Returns the
/// referenced blob expectations keyed by digest when the manifest is valid.
fn audit_manifest(
    bytes: &[u8],
    report: &mut StoreAuditReport,
) -> Option<BTreeMap<String, BlobExpectation>> {
    report.manifest_valid = false;
    let Ok(text) = std::str::from_utf8(bytes) else {
        report.manifest_sha256 = sha256_hex(bytes);
        report
            .issues
            .push("manifest is not valid UTF-8".to_string());
        return None;
    };
    let Some(trimmed_end) = text.strip_suffix('\n') else {
        report.manifest_sha256 = sha256_hex(bytes);
        report
            .issues
            .push("manifest missing trailing newline".to_string());
        return None;
    };
    let split_idx = trimmed_end.rfind('\n').map_or(0, |idx| idx + 1);
    let body = &text[..split_idx];
    let trailer = &trimmed_end[split_idx..];
    let actual_sha = sha256_hex(body.as_bytes());
    report.manifest_sha256.clone_from(&actual_sha);

    let Some(expected_sha) = trailer.strip_prefix(TRAILER_PREFIX) else {
        report
            .issues
            .push("manifest missing manifest_sha256 trailer".to_string());
        return None;
    };
    if let Err(e) = validate_sha256_hex(expected_sha, MANIFEST_FILE) {
        report
            .issues
            .push(format!("manifest trailer malformed: {e}"));
        return None;
    }
    if expected_sha != actual_sha {
        report.issues.push(format!(
            "manifest checksum mismatch: trailer {expected_sha}, body {actual_sha}"
        ));
        return None;
    }

    // Split exactly like the loader: `\n` only, so a CRLF manifest keeps its `\r`
    // and is rejected instead of being silently normalized.
    let Some(trimmed_body) = body.strip_suffix('\n') else {
        report
            .issues
            .push("manifest body missing newline".to_string());
        return None;
    };
    let mut lines = trimmed_body.split('\n');
    let schema_line = lines.next().unwrap_or("");
    report.schema = schema_line
        .strip_prefix("schema=")
        .unwrap_or(schema_line)
        .to_string();
    if schema_line != format!("schema={STORE_SCHEMA}") {
        report
            .issues
            .push(format!("unsupported store schema '{schema_line}'"));
        return None;
    }
    let next_id_line = lines.next().unwrap_or("");
    let next_id = match next_id_line
        .strip_prefix("next_id=")
        .and_then(|raw| raw.parse::<u64>().ok())
    {
        Some(v) if v >= 1 => v,
        _ => {
            report
                .issues
                .push(format!("invalid next_id line '{next_id_line}'"));
            return None;
        }
    };

    let mut expectations: BTreeMap<String, BlobExpectation> = BTreeMap::new();
    let mut ids: BTreeSet<u64> = BTreeSet::new();
    let mut uris: BTreeSet<String> = BTreeSet::new();
    let mut prov_ids: BTreeSet<u64> = BTreeSet::new();
    let mut meta_keys: BTreeSet<(u64, String)> = BTreeSet::new();
    let mut prov_param_keys: BTreeSet<(u64, String)> = BTreeSet::new();
    let mut dep_edges: Vec<(u64, u64)> = Vec::new();
    let mut structural_issues = Vec::new();

    for (idx, raw_line) in lines.enumerate() {
        let line_no = idx + 3;
        let result = if let Some(rest) = raw_line.strip_prefix("record ") {
            audit_record_line(rest, next_id, &mut ids, &mut uris, &mut expectations)
        } else if let Some(rest) = raw_line.strip_prefix("meta ") {
            audit_id_line(rest, "id", &ids, "meta")
                .and_then(|id| audit_unique_key_val(rest, id, &mut meta_keys, "metadata key"))
        } else if let Some(rest) = raw_line.strip_prefix("dep ") {
            audit_dep_line(rest).map(|(from, to)| {
                dep_edges.push((from, to));
                from
            })
        } else if let Some(rest) = raw_line.strip_prefix("prov ") {
            audit_id_line(rest, "id", &ids, "prov").and_then(|id| {
                audit_prov_fields(rest)?;
                if prov_ids.insert(id) {
                    Ok(id)
                } else {
                    Err(format!("duplicate provenance for asset {id}"))
                }
            })
        } else if let Some(rest) = raw_line.strip_prefix("prov_param ") {
            audit_id_line(rest, "id", &prov_ids, "prov_param").and_then(|id| {
                audit_unique_key_val(rest, id, &mut prov_param_keys, "provenance param")
            })
        } else {
            Err(format!("unrecognized manifest line '{raw_line}'"))
        };
        if let Err(msg) = result {
            structural_issues.push(format!("manifest line {line_no}: {msg}"));
        }
    }

    // Like the loader's `pending_deps`, edges are checked only once every record
    // is known, so a `dep` line may precede the records it names.
    if structural_issues.is_empty()
        && let Err(msg) = audit_dep_graph(&ids, &dep_edges)
    {
        structural_issues.push(format!("manifest dependency graph: {msg}"));
    }

    if !structural_issues.is_empty() {
        report.issues.extend(structural_issues);
        return None;
    }
    report.asset_count = ids.len();
    report.referenced_blobs = expectations.len();
    report.manifest_valid = true;
    Some(expectations)
}

fn audit_record_line(
    line: &str,
    next_id: u64,
    ids: &mut BTreeSet<u64>,
    uris: &mut BTreeSet<String>,
    expectations: &mut BTreeMap<String, BlobExpectation>,
) -> Result<u64, String> {
    let fields = parse_kv_tokens(line).map_err(|e| e.to_string())?;
    let id = parse_u64_field(&fields, "id").map_err(|e| e.to_string())?;
    if id == 0 || id >= next_id {
        return Err(format!("asset id {id} out of range 1..{next_id}"));
    }
    require_field(&fields, "kind")
        .and_then(str::parse::<AssetKind>)
        .map_err(|e| e.to_string())?;
    if parse_u64_field(&fields, "version").map_err(|e| e.to_string())? == 0 {
        return Err(format!("asset {id} has invalid version 0"));
    }
    let fnv_raw = require_field(&fields, "fnv64").map_err(|e| e.to_string())?;
    if fnv_raw.len() != 16
        || !fnv_raw
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!("invalid fnv64 hex '{fnv_raw}'"));
    }
    let fnv64 =
        u64::from_str_radix(fnv_raw, 16).map_err(|_| format!("invalid fnv64 '{fnv_raw}'"))?;
    let sha = require_field(&fields, "sha256").map_err(|e| e.to_string())?;
    let len = parse_u64_field(&fields, "len").map_err(|e| e.to_string())?;
    let uri = require_field(&fields, "uri")
        .and_then(percent_decode)
        .map_err(|e| e.to_string())?;
    validate_sha256_hex(sha, &uri).map_err(|e| e.to_string())?;
    if uri.is_empty() {
        return Err(format!("asset {id} has an empty uri"));
    }
    if !ids.insert(id) {
        return Err(format!("duplicate asset id {id}"));
    }
    if !uris.insert(uri.clone()) {
        return Err(format!("duplicate asset uri '{uri}'"));
    }
    let expected = BlobExpectation { len, fnv64 };
    match expectations.get(sha) {
        Some(prior) if *prior != expected => Err(format!(
            "blob {sha} declared with conflicting length/fnv64 by '{uri}'"
        )),
        Some(_) => Ok(id),
        None => {
            expectations.insert(sha.to_string(), expected);
            Ok(id)
        }
    }
}

fn audit_id_line(line: &str, key: &str, known: &BTreeSet<u64>, kind: &str) -> Result<u64, String> {
    let fields = parse_kv_tokens(line).map_err(|e| e.to_string())?;
    let id = parse_u64_field(&fields, key).map_err(|e| e.to_string())?;
    if !known.contains(&id) {
        return Err(format!("{kind} line references unknown asset {id}"));
    }
    for (field, raw) in &fields {
        if *field != key {
            percent_decode(raw).map_err(|e| e.to_string())?;
        }
    }
    Ok(id)
}

/// Require `key` and `val` (as the loader's `parse_meta_line` does) and reject a
/// repeated `(id, key)` pair, matching the loader's duplicate-key checks.
fn audit_unique_key_val(
    line: &str,
    id: u64,
    seen: &mut BTreeSet<(u64, String)>,
    what: &str,
) -> Result<u64, String> {
    let fields = parse_kv_tokens(line).map_err(|e| e.to_string())?;
    let key = require_field(&fields, "key")
        .and_then(percent_decode)
        .map_err(|e| e.to_string())?;
    require_field(&fields, "val")
        .and_then(percent_decode)
        .map_err(|e| e.to_string())?;
    if !seen.insert((id, key.clone())) {
        return Err(format!("duplicate {what} '{key}' for asset {id}"));
    }
    Ok(id)
}

/// Mirror the loader's `parse_prov_line` field checks: `tool`, `ver`, `transform`,
/// a `u128` `ts`, and `parents` as comma-separated SHA-256 hex digests.
fn audit_prov_fields(line: &str) -> Result<(), String> {
    let fields = parse_kv_tokens(line).map_err(|e| e.to_string())?;
    for key in ["tool", "ver", "transform"] {
        require_field(&fields, key)
            .and_then(percent_decode)
            .map_err(|e| e.to_string())?;
    }
    let ts_raw = require_field(&fields, "ts").map_err(|e| e.to_string())?;
    ts_raw
        .parse::<u128>()
        .map_err(|_| format!("invalid timestamp '{ts_raw}'"))?;
    let parents_raw = require_field(&fields, "parents")
        .and_then(percent_decode)
        .map_err(|e| e.to_string())?;
    if !parents_raw.is_empty() {
        for h in parents_raw.split(',') {
            validate_sha256_hex(h, "provenance parent").map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn audit_dep_line(line: &str) -> Result<(u64, u64), String> {
    let fields = parse_kv_tokens(line).map_err(|e| e.to_string())?;
    let from = parse_u64_field(&fields, "from").map_err(|e| e.to_string())?;
    let to = parse_u64_field(&fields, "to").map_err(|e| e.to_string())?;
    Ok((from, to))
}

/// Check every edge endpoint against the full record set and run the same Kahn
/// topological check as `AssetDb::add_dependencies_batch_kahn`.
fn audit_dep_graph(known: &BTreeSet<u64>, edges: &[(u64, u64)]) -> Result<(), String> {
    let mut fwd: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    let mut rev: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    for &(from, to) in edges {
        for id in [from, to] {
            if !known.contains(&id) {
                return Err(format!("dep line references unknown asset {id}"));
            }
        }
        if from == to {
            return Err(format!("dep line is a self-edge on asset {from}"));
        }
        if fwd.entry(from).or_default().insert(to) {
            rev.entry(to).or_default().insert(from);
        }
    }

    let mut out_deg: BTreeMap<u64, usize> = BTreeMap::new();
    let mut queue = VecDeque::new();
    for &id in known {
        let deg = fwd.get(&id).map_or(0, BTreeSet::len);
        out_deg.insert(id, deg);
        if deg == 0 {
            queue.push_back(id);
        }
    }
    let mut visited = 0usize;
    while let Some(u) = queue.pop_front() {
        visited += 1;
        for &dependent in rev.get(&u).into_iter().flatten() {
            if let Some(d) = out_deg.get_mut(&dependent)
                && *d > 0
            {
                *d -= 1;
                if *d == 0 {
                    queue.push_back(dependent);
                }
            }
        }
    }
    if visited == known.len() {
        return Ok(());
    }
    let cyclic: Vec<String> = out_deg
        .iter()
        .filter(|&(_, &d)| d > 0)
        .map(|(id, _)| id.to_string())
        .collect();
    Err(format!(
        "dependency cycle among assets {}",
        cyclic.join(", ")
    ))
}

/// Stream each referenced blob through SHA-256 and FNV-1a in fixed-size chunks.
fn audit_referenced_blobs(
    blobs_dir: &Path,
    entries: &BTreeMap<String, (u64, bool)>,
    expectations: &BTreeMap<String, BlobExpectation>,
    report: &mut StoreAuditReport,
) -> AssetDbResult<()> {
    let mut buf = vec![0u8; 64 * 1024];
    for (sha, expected) in expectations {
        let Some(&(_, is_file)) = entries.get(sha) else {
            report.missing_blobs.push(sha.clone());
            report.issues.push(format!("missing blob blobs/{sha}"));
            continue;
        };
        if !is_file {
            report.corrupt_blobs.push(sha.clone());
            report
                .issues
                .push(format!("blob blobs/{sha} is not a regular file"));
            continue;
        }
        let path = blobs_dir.join(sha);
        let mut file = File::open(&path).map_err(|e| io_err(&path, e))?;
        let mut hasher = Sha256Hasher::new();
        let mut fnv = FNV1A64_OFFSET;
        let mut len = 0u64;
        loop {
            let n = file.read(&mut buf).map_err(|e| io_err(&path, e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            fnv = fnv1a64_update(fnv, &buf[..n]);
            len += n as u64;
        }
        let actual_sha = hasher.finalize_hex();
        let mut problems = Vec::new();
        if actual_sha != *sha {
            problems.push(format!("sha256 {actual_sha}"));
        }
        if len != expected.len {
            problems.push(format!("length {len} (expected {})", expected.len));
        }
        if fnv != expected.fnv64 {
            problems.push(format!(
                "fnv64 {fnv:016x} (expected {:016x})",
                expected.fnv64
            ));
        }
        if !problems.is_empty() {
            report.corrupt_blobs.push(sha.clone());
            report
                .issues
                .push(format!("corrupt blob blobs/{sha}: {}", problems.join(", ")));
        }
    }
    Ok(())
}

impl AssetDb {
    /// Diff this snapshot against `baseline`, matching assets by [`AssetId`].
    ///
    /// `added` lists assets only in `self`, `removed` those only in `baseline`, and
    /// `modified` those whose URI, kind, version, content hash, payload size or
    /// metadata differ. Dependency edges are compared by ID pair and rendered with
    /// URIs. Every list is sorted, so the result is deterministic.
    pub fn diff_against(&self, baseline: &AssetDb) -> AssetDiff {
        let current: BTreeMap<AssetId, &AssetRecord> = self.records().map(|r| (r.id, r)).collect();
        let base: BTreeMap<AssetId, &AssetRecord> = baseline.records().map(|r| (r.id, r)).collect();

        let mut diff = AssetDiff::default();
        for (id, rec) in &current {
            match base.get(id) {
                None => diff.added.push(rec.uri.clone()),
                Some(old) if record_changed(old, rec) => diff.modified.push(rec.uri.clone()),
                Some(_) => {}
            }
        }
        for (id, rec) in &base {
            if !current.contains_key(id) {
                diff.removed.push(rec.uri.clone());
            }
        }

        let edges_of = |db: &AssetDb, recs: &BTreeMap<AssetId, &AssetRecord>| {
            recs.keys()
                .flat_map(|&from| db.dependencies(from).into_iter().map(move |to| (from, to)))
                .collect::<BTreeSet<(AssetId, AssetId)>>()
        };
        let current_edges = edges_of(self, &current);
        let base_edges = edges_of(baseline, &base);
        let uri_of = |recs: &BTreeMap<AssetId, &AssetRecord>, id: AssetId| {
            recs.get(&id)
                .map_or_else(|| format!("{id:?}"), |r| r.uri.clone())
        };
        for &(from, to) in current_edges.difference(&base_edges) {
            diff.dependency_changes.push(format!(
                "added {} -> {}",
                uri_of(&current, from),
                uri_of(&current, to)
            ));
        }
        for &(from, to) in base_edges.difference(&current_edges) {
            diff.dependency_changes.push(format!(
                "removed {} -> {}",
                uri_of(&base, from),
                uri_of(&base, to)
            ));
        }

        diff.added.sort();
        diff.removed.sort();
        diff.modified.sort();
        diff.dependency_changes.sort();
        diff
    }
}

fn record_changed(old: &AssetRecord, new: &AssetRecord) -> bool {
    old.uri != new.uri
        || old.kind != new.kind
        || old.version != new.version
        || old.content_hash != new.content_hash
        || old.payload.len() != new.payload.len()
        || old.metadata != new.metadata
        || old.payload != new.payload
}
