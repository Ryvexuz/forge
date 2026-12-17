//! On-disk content-addressed blob storage and deterministic manifest persistence.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::lock::{AdvisoryFileLock, LockPolicy};
use crate::sha256::sha256_hex;
use crate::{AssetDb, AssetDbError, AssetId, AssetKind, AssetRecord, ProvenanceRecord, fnv1a_64};

const MANIFEST_FILE: &str = "manifest.txt";
const BLOBS_DIR: &str = "blobs";
const STORE_LOCK_FILE: &str = "store.lock";
const STORE_SCHEMA: &str = "bsdb-v1";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn append_record(manifest_body: &mut String, rec: &AssetRecord, digest_hex: &str) {
    manifest_body.push_str(&format!(
        "record id={} kind={} version={} fnv64={:016x} sha256={} len={} uri={}\n",
        rec.id.0,
        rec.kind.as_str(),
        rec.version,
        rec.content_hash,
        digest_hex,
        rec.payload.len(),
        percent_encode(&rec.uri),
    ));
}

fn append_metadata(manifest_body: &mut String, rec: &AssetRecord) {
    for (k, v) in &rec.metadata {
        manifest_body.push_str(&format!(
            "meta id={} key={} val={}\n",
            rec.id.0,
            percent_encode(k),
            percent_encode(v),
        ));
    }
}

/// The canonical manifest of an isolated source, with no derived edges or provenance.
pub(crate) fn source_digest(rec: &AssetRecord) -> Result<String, AssetDbError> {
    if rec.id.0 == 0 || rec.id.0 >= u64::MAX - 1 || rec.version == 0 || rec.version == u64::MAX
        || rec.uri.is_empty() || rec.content_hash != fnv1a_64(&rec.payload)
    {
        return Err(AssetDbError::RevisionMismatch(rec.id));
    }
    let mut body = format!("schema={STORE_SCHEMA}\nnext_id={}\n", rec.id.0 + 1);
    append_record(&mut body, rec, &sha256_hex(&rec.payload));
    append_metadata(&mut body, rec);
    Ok(sha256_hex(body.as_bytes()))
}

pub(crate) fn save_db_to_dir(db: &AssetDb, dir: &Path) -> Result<String, AssetDbError> {
    validate_store_dir_path(dir)?;
    let blobs_dir = dir.join(BLOBS_DIR);
    fs::create_dir_all(&blobs_dir).map_err(|e| io_err(&blobs_dir, e))?;
    let _lock = AdvisoryFileLock::acquire(
        dir.join(STORE_LOCK_FILE),
        "asset-db-save",
        LockPolicy::default(),
    )?;

    // Write every unique content blob before updating the manifest so the manifest
    // never references a missing or partially written blob.
    let mut written_blobs: HashMap<String, usize> = HashMap::new();
    let mut manifest_body = String::new();
    manifest_body.push_str(&format!("schema={STORE_SCHEMA}\n"));
    manifest_body.push_str(&format!("next_id={}\n", db.next_id));

    let live = db.sorted_live_slot_ids();
    for &(_, slot_idx) in &live {
        let rec = db.slots[slot_idx as usize]
            .record
            .as_ref()
            .expect("live slot record");
        let computed_fnv = fnv1a_64(&rec.payload);
        if computed_fnv != rec.content_hash {
            return Err(AssetDbError::HashMismatch {
                uri: rec.uri.clone(),
                expected: format!("{:016x}", rec.content_hash),
                actual: format!("{computed_fnv:016x}"),
            });
        }
        let digest_hex = sha256_hex(&rec.payload);
        if !written_blobs.contains_key(&digest_hex) {
            let blob_path = blobs_dir.join(&digest_hex);
            ensure_blob_on_disk(&blob_path, &digest_hex, &rec.payload)?;
            written_blobs.insert(digest_hex.clone(), rec.payload.len());
        }

        append_record(&mut manifest_body, rec, &digest_hex);
    }

    for &(_, slot_idx) in &live {
        let rec = db.slots[slot_idx as usize]
            .record
            .as_ref()
            .expect("live slot record");
        append_metadata(&mut manifest_body, rec);
    }

    for &(from_id, _) in &live {
        for to_id in db.dependencies(from_id) {
            manifest_body.push_str(&format!("dep from={} to={}\n", from_id.0, to_id.0));
        }
    }

    for &(asset_id, slot_idx) in &live {
        if let Some(prov) = &db.slots[slot_idx as usize].provenance {
            let parents = prov.parent_hashes.join(",");
            manifest_body.push_str(&format!(
                "prov id={} tool={} ver={} transform={} ts={} parents={}\n",
                asset_id.0,
                percent_encode(&prov.creator_tool),
                percent_encode(&prov.creator_version),
                percent_encode(&prov.transform_id),
                prov.timestamp_unix_ms,
                percent_encode(&parents),
            ));
            for (pk, pv) in &prov.params {
                manifest_body.push_str(&format!(
                    "prov_param id={} key={} val={}\n",
                    asset_id.0,
                    percent_encode(pk),
                    percent_encode(pv),
                ));
            }
        }
    }

    let manifest_digest = sha256_hex(manifest_body.as_bytes());
    manifest_body.push_str(&format!("manifest_sha256={manifest_digest}\n"));

    let manifest_path = dir.join(MANIFEST_FILE);
    // This rename is the commit point. Return the digest of those exact bytes
    // without reopening a path that another writer could already have replaced.
    atomic_write_file(&manifest_path, manifest_body.as_bytes())?;
    Ok(manifest_digest)
}

pub(crate) fn load_db_from_dir(dir: &Path) -> Result<(AssetDb, String), AssetDbError> {
    validate_store_dir_path(dir)?;
    let manifest_path = dir.join(MANIFEST_FILE);
    ensure_not_symlink(&manifest_path)?;
    let manifest_text = fs::read_to_string(&manifest_path).map_err(|e| io_err(&manifest_path, e))?;

    let (body, expected_manifest_sha) = split_and_verify_manifest_trailer(&manifest_text)?;
    let actual_manifest_sha = sha256_hex(body.as_bytes());
    if actual_manifest_sha != expected_manifest_sha {
        return Err(AssetDbError::HashMismatch {
            uri: MANIFEST_FILE.to_string(),
            expected: expected_manifest_sha.to_string(),
            actual: actual_manifest_sha,
        });
    }

    let trimmed_body = body
        .strip_suffix('\n')
        .ok_or_else(|| AssetDbError::CorruptStore("manifest body missing newline".to_string()))?;
    let mut lines = trimmed_body.split('\n');
    let schema_line = lines
        .next()
        .ok_or_else(|| AssetDbError::CorruptStore("missing schema header".to_string()))?;
    if schema_line != format!("schema={STORE_SCHEMA}") {
        return Err(AssetDbError::CorruptStore(format!(
            "unsupported store schema '{schema_line}'"
        )));
    }

    let next_id_line = lines
        .next()
        .ok_or_else(|| AssetDbError::CorruptStore("missing next_id header".to_string()))?;
    let next_id: u64 = next_id_line
        .strip_prefix("next_id=")
        .ok_or_else(|| AssetDbError::CorruptStore(format!("invalid next_id line '{next_id_line}'")))?
        .parse()
        .map_err(|_| AssetDbError::CorruptStore(format!("invalid next_id value '{next_id_line}'")))?;
    if next_id == 0 {
        return Err(AssetDbError::CorruptStore("next_id must be >= 1".to_string()));
    }

    let blobs_dir = dir.join(BLOBS_DIR);
    let mut db = AssetDb {
        next_id,
        ..AssetDb::default()
    };
    let mut blob_cache: HashMap<String, Arc<Vec<u8>>> = HashMap::new();
    let mut pending_deps: Vec<(AssetId, AssetId)> = Vec::new();

    for raw_line in lines {
        if let Some(rest) = raw_line.strip_prefix("record ") {
            let rec = parse_and_load_record(rest, next_id, &blobs_dir, &mut blob_cache)?;
            db.insert_loaded_record(rec)?;
        } else if let Some(rest) = raw_line.strip_prefix("meta ") {
            let (id, key, val) = parse_meta_line(rest)?;
            let rec = db
                .get_record_mut(id)
                .ok_or_else(|| AssetDbError::NotFound(format!("{id:?}")))?;
            if rec.metadata.insert(key.clone(), val).is_some() {
                return Err(AssetDbError::CorruptStore(format!(
                    "duplicate metadata key '{key}' for {id:?}"
                )));
            }
        } else if let Some(rest) = raw_line.strip_prefix("dep ") {
            pending_deps.push(parse_dep_line(rest)?);
        } else if let Some(rest) = raw_line.strip_prefix("prov ") {
            let (id, prov) = parse_prov_line(rest)?;
            db.insert_loaded_provenance(id, prov)?;
        } else if let Some(rest) = raw_line.strip_prefix("prov_param ") {
            let (id, key, val) = parse_meta_line(rest)?;
            let prov = db.provenance_mut(id).ok_or_else(|| {
                AssetDbError::CorruptStore(format!("prov_param without prov for {id:?}"))
            })?;
            if prov.params.insert(key.clone(), val).is_some() {
                return Err(AssetDbError::CorruptStore(format!(
                    "duplicate provenance param '{key}' for {id:?}"
                )));
            }
        } else {
            return Err(AssetDbError::CorruptStore(format!(
                "unrecognized manifest line '{raw_line}'"
            )));
        }
    }

    db.add_dependencies_batch_kahn(&pending_deps)?;

    Ok((db, actual_manifest_sha))
}

fn split_and_verify_manifest_trailer(text: &str) -> Result<(&str, &str), AssetDbError> {
    let trimmed_end = text
        .strip_suffix('\n')
        .ok_or_else(|| AssetDbError::CorruptStore("manifest missing trailing newline".to_string()))?;
    let split_idx = trimmed_end.rfind('\n').map(|idx| idx + 1).unwrap_or(0);
    let body = &text[..split_idx];
    let trailer = &trimmed_end[split_idx..];
    let expected_sha = trailer.strip_prefix("manifest_sha256=").ok_or_else(|| {
        AssetDbError::CorruptStore("manifest missing manifest_sha256 trailer".to_string())
    })?;
    validate_sha256_hex(expected_sha, MANIFEST_FILE)?;
    Ok((body, expected_sha))
}

fn parse_and_load_record(
    line: &str,
    next_id: u64,
    blobs_dir: &Path,
    blob_cache: &mut HashMap<String, Arc<Vec<u8>>>,
) -> Result<AssetRecord, AssetDbError> {
    let fields = parse_kv_tokens(line)?;
    let id_val = parse_u64_field(&fields, "id")?;
    if id_val == 0 || id_val >= next_id {
        return Err(AssetDbError::CorruptStore(format!(
            "asset id {id_val} out of range 1..{next_id}"
        )));
    }
    let kind_raw = require_field(&fields, "kind")?;
    let kind = kind_raw.parse::<AssetKind>()?;
    let version = parse_u64_field(&fields, "version")?;
    if version == 0 {
        return Err(AssetDbError::CorruptStore(format!(
            "asset {id_val} has invalid version 0"
        )));
    }
    let fnv_raw = require_field(&fields, "fnv64")?;
    if fnv_raw.len() != 16 || !fnv_raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(AssetDbError::CorruptStore(format!(
            "invalid fnv64 hex '{fnv_raw}'"
        )));
    }
    let expected_fnv = u64::from_str_radix(fnv_raw, 16)
        .map_err(|_| AssetDbError::CorruptStore(format!("invalid fnv64 '{fnv_raw}'")))?;

    let expected_sha = require_field(&fields, "sha256")?;
    let expected_len = parse_u64_field(&fields, "len")? as usize;
    let uri = percent_decode(require_field(&fields, "uri")?)?;
    validate_sha256_hex(expected_sha, &uri)?;

    let payload = if let Some(cached) = blob_cache.get(expected_sha) {
        if cached.len() != expected_len {
            return Err(AssetDbError::CorruptStore(format!(
                "blob length mismatch for '{uri}': expected {expected_len}, cached {}",
                cached.len()
            )));
        }
        let cached_fnv = fnv1a_64(cached);
        if cached_fnv != expected_fnv {
            return Err(AssetDbError::HashMismatch {
                uri,
                expected: format!("{expected_fnv:016x}"),
                actual: format!("{cached_fnv:016x}"),
            });
        }
        Arc::clone(cached)
    } else {
        let blob_path = blobs_dir.join(expected_sha);
        ensure_not_symlink(&blob_path)?;
        let bytes = fs::read(&blob_path).map_err(|e| io_err(&blob_path, e))?;
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != expected_sha {
            return Err(AssetDbError::HashMismatch {
                uri,
                expected: expected_sha.to_string(),
                actual: actual_sha,
            });
        }
        if bytes.len() != expected_len {
            return Err(AssetDbError::CorruptStore(format!(
                "blob length mismatch for '{uri}': expected {expected_len}, got {}",
                bytes.len()
            )));
        }
        let actual_fnv = fnv1a_64(&bytes);
        if actual_fnv != expected_fnv {
            return Err(AssetDbError::HashMismatch {
                uri,
                expected: format!("{expected_fnv:016x}"),
                actual: format!("{actual_fnv:016x}"),
            });
        }
        let arc = Arc::new(bytes);
        blob_cache.insert(expected_sha.to_string(), Arc::clone(&arc));
        arc
    };

    Ok(AssetRecord {
        id: AssetId(id_val),
        uri,
        kind,
        version,
        content_hash: expected_fnv,
        payload,
        metadata: BTreeMap::new(),
    })
}

fn parse_meta_line(line: &str) -> Result<(AssetId, String, String), AssetDbError> {
    let fields = parse_kv_tokens(line)?;
    let id = AssetId(parse_u64_field(&fields, "id")?);
    let key = percent_decode(require_field(&fields, "key")?)?;
    let val = percent_decode(require_field(&fields, "val")?)?;
    Ok((id, key, val))
}

fn parse_dep_line(line: &str) -> Result<(AssetId, AssetId), AssetDbError> {
    let fields = parse_kv_tokens(line)?;
    let from = AssetId(parse_u64_field(&fields, "from")?);
    let to = AssetId(parse_u64_field(&fields, "to")?);
    Ok((from, to))
}

fn parse_prov_line(line: &str) -> Result<(AssetId, ProvenanceRecord), AssetDbError> {
    let fields = parse_kv_tokens(line)?;
    let id = AssetId(parse_u64_field(&fields, "id")?);
    let creator_tool = percent_decode(require_field(&fields, "tool")?)?;
    let creator_version = percent_decode(require_field(&fields, "ver")?)?;
    let transform_id = percent_decode(require_field(&fields, "transform")?)?;
    let ts_raw = require_field(&fields, "ts")?;
    let timestamp_unix_ms = ts_raw
        .parse::<u128>()
        .map_err(|_| AssetDbError::CorruptStore(format!("invalid timestamp '{ts_raw}'")))?;
    let parents_raw = percent_decode(require_field(&fields, "parents")?)?;
    let mut parent_hashes = Vec::new();
    if !parents_raw.is_empty() {
        for h in parents_raw.split(',') {
            validate_sha256_hex(h, "provenance parent")?;
            parent_hashes.push(h.to_string());
        }
    }
    Ok((
        id,
        ProvenanceRecord {
            creator_tool,
            creator_version,
            parent_hashes,
            params: BTreeMap::new(),
            transform_id,
            timestamp_unix_ms,
        },
    ))
}

pub(crate) fn parse_kv_tokens(line: &str) -> Result<BTreeMap<&str, &str>, AssetDbError> {
    let mut map = BTreeMap::new();
    for tok in line.split(' ') {
        let (k, v) = tok
            .split_once('=')
            .ok_or_else(|| AssetDbError::CorruptStore(format!("malformed token '{tok}'")))?;
        if map.insert(k, v).is_some() {
            return Err(AssetDbError::CorruptStore(format!(
                "duplicate field '{k}'"
            )));
        }
    }
    Ok(map)
}

pub(crate) fn require_field<'a>(fields: &BTreeMap<&str, &'a str>, key: &str) -> Result<&'a str, AssetDbError> {
    fields
        .get(key)
        .copied()
        .ok_or_else(|| AssetDbError::CorruptStore(format!("missing field '{key}'")))
}

pub(crate) fn parse_u64_field(fields: &BTreeMap<&str, &str>, key: &str) -> Result<u64, AssetDbError> {
    let raw = require_field(fields, key)?;
    raw.parse::<u64>()
        .map_err(|_| AssetDbError::CorruptStore(format!("invalid integer '{raw}' for '{key}'")))
}

pub(crate) fn validate_sha256_hex(hex: &str, context: &str) -> Result<(), AssetDbError> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(AssetDbError::CorruptStore(format!(
            "invalid sha256 hex '{hex}' for '{context}'"
        )));
    }
    Ok(())
}

pub(crate) fn ensure_blob_on_disk(blob_path: &Path, expected_sha: &str, payload: &[u8]) -> Result<(), AssetDbError> {
    if let Ok(meta) = fs::symlink_metadata(blob_path) {
        if meta.file_type().is_symlink() {
            return Err(AssetDbError::CorruptStore(format!(
                "refusing symlink blob path {}",
                blob_path.display()
            )));
        }
        if meta.is_file()
            && meta.len() == payload.len() as u64
            && let Ok(existing) = fs::read(blob_path)
            && sha256_hex(&existing) == expected_sha
        {
            return Ok(());
        }
    }
    atomic_write_file(blob_path, payload)
}

pub(crate) fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<(), AssetDbError> {
    let parent = path.parent().ok_or_else(|| {
        AssetDbError::CorruptStore(format!("path '{}' has no parent", path.display()))
    })?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| AssetDbError::CorruptStore(format!("invalid filename '{}'", path.display())))?;

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".tmp.{file_name}.{}.{seq}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        rename_for_commit(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(io_err(path, err));
    }
    Ok(())
}

#[cfg(not(test))]
fn rename_for_commit(tmp_path: &Path, path: &Path) -> std::io::Result<()> {
    fs::rename(tmp_path, path)
}

#[cfg(test)]
fn rename_for_commit(tmp_path: &Path, path: &Path) -> std::io::Result<()> {
    tests::rename_or_inject(tmp_path, path)
}

pub(crate) fn ensure_not_symlink(path: &Path) -> Result<(), AssetDbError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(AssetDbError::CorruptStore(format!(
                    "refusing symlink path {}",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(e) => Err(io_err(path, e)),
    }
}

fn validate_store_dir_path(dir: &Path) -> Result<(), AssetDbError> {
    let raw = dir.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return Err(AssetDbError::CorruptStore("invalid store directory path".to_string()));
    }
    Ok(())
}

pub(crate) fn io_err(path: &Path, err: std::io::Error) -> AssetDbError {
    AssetDbError::Io {
        path: PathBuf::from(path),
        message: err.to_string(),
    }
}

pub(crate) fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

pub(crate) fn percent_decode(input: &str) -> Result<String, AssetDbError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(AssetDbError::CorruptStore(format!(
                    "truncated percent escape in '{input}'"
                )));
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| AssetDbError::CorruptStore("decoded manifest string is not valid UTF-8".to_string()))
}

fn hex_nibble(b: u8) -> Result<u8, AssetDbError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(AssetDbError::CorruptStore(format!(
            "invalid hex escape byte '{b}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    type RenameHook = Box<dyn FnMut(&Path, &Path) -> std::io::Result<()>>;

    thread_local! {
        static RENAME_HOOK: RefCell<Option<RenameHook>> = RefCell::new(None);
    }

    pub(super) fn rename_or_inject(tmp_path: &Path, path: &Path) -> std::io::Result<()> {
        RENAME_HOOK.with(|slot| {
            let mut guard = slot.borrow_mut();
            if let Some(hook) = guard.as_mut() {
                hook(tmp_path, path)
            } else {
                fs::rename(tmp_path, path)
            }
        })
    }

    struct RenameHookGuard;

    impl RenameHookGuard {
        fn install(hook: impl FnMut(&Path, &Path) -> std::io::Result<()> + 'static) -> Self {
            RENAME_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(hook));
            });
            Self
        }
    }

    impl Drop for RenameHookGuard {
        fn drop(&mut self) {
            RENAME_HOOK.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }

    struct TempStoreDir(PathBuf);

    impl TempStoreDir {
        fn new(prefix: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "asset_db_store_unit_{prefix}_{}_{seq}",
                std::process::id(),
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create unit temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempStoreDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sorted_entry_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn manifest_commit_rename_failure_cleans_temp_and_preserves_old_revision() {
        let dir = TempStoreDir::new("manifest_commit_fail");
        let mut db = AssetDb::new();
        let id = db.upsert("src", AssetKind::Texture, vec![1], BTreeMap::new());
        let old = db.save_revision(dir.path(), id).unwrap();

        let manifest_path = dir.path().join(MANIFEST_FILE);
        let blobs_dir = dir.path().join(BLOBS_DIR);
        let committed_manifest = fs::read(&manifest_path).unwrap();
        let v1_sha = sha256_hex(&[1]);
        let v2_sha = sha256_hex(&[2]);

        db.upsert("src", AssetKind::Texture, vec![2], BTreeMap::new());

        let observed_tmp: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
        {
            let target_manifest = manifest_path.clone();
            let lock_path = dir.path().join(STORE_LOCK_FILE);
            let committed_copy = committed_manifest.clone();
            let observed = Rc::clone(&observed_tmp);
            let _hook = RenameHookGuard::install(move |tmp_path, target| {
                if target == target_manifest {
                    assert!(
                        tmp_path.is_file(),
                        "manifest temp file must exist on disk before rename"
                    );
                    let tmp_name = tmp_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .expect("utf-8 temp filename");
                    assert!(
                        tmp_name.starts_with(".tmp.manifest.txt."),
                        "unexpected temp filename {tmp_name}"
                    );
                    let staged_manifest = fs::read_to_string(tmp_path).expect("read staged temp");
                    assert!(staged_manifest.contains("version=2 "));
                    assert!(staged_manifest.contains("manifest_sha256="));
                    assert_eq!(
                        fs::read(&target_manifest).unwrap(),
                        committed_copy,
                        "old committed manifest must remain intact prior to rename"
                    );
                    assert!(
                        lock_path.is_file(),
                        "store.lock must be held at the manifest rename commit point"
                    );
                    *observed.borrow_mut() = Some(tmp_path.to_path_buf());
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "injected manifest rename failure",
                    ))
                } else {
                    fs::rename(tmp_path, target)
                }
            });

            let err = db.save_revision(dir.path(), id).unwrap_err();
            assert!(
                matches!(
                    err,
                    AssetDbError::Io { ref path, ref message }
                        if path == &manifest_path && message.contains("injected manifest rename failure")
                ),
                "expected Io error on manifest.txt from injected rename failure, got {err:?}"
            );
        }

        let created_tmp = observed_tmp
            .borrow()
            .clone()
            .expect("rename hook must have intercepted the manifest commit");
        assert!(
            !created_tmp.exists(),
            "atomic_write_file must clean up {} after rename failure",
            created_tmp.display()
        );
        assert_eq!(fs::read(&manifest_path).unwrap(), committed_manifest);
        assert_eq!(fs::read(blobs_dir.join(&v2_sha)).unwrap(), [2]);
        assert_eq!(
            sorted_entry_names(dir.path()),
            vec!["blobs", "manifest.txt", "store.lock.guard"]
        );
        let mut expected_blobs = vec![v1_sha, v2_sha];
        expected_blobs.sort();
        assert_eq!(sorted_entry_names(&blobs_dir), expected_blobs);

        let active = AssetDb::load_revision(dir.path(), &old).unwrap();
        assert_eq!(active.get(id).unwrap().version, 1);
        assert_eq!(active.get(id).unwrap().payload.as_slice(), [1]);

        // Retrying without the injected failure commits version 2 cleanly.
        let new = db.save_revision(dir.path(), id).unwrap();
        assert_eq!(
            sorted_entry_names(dir.path()),
            vec!["blobs", "manifest.txt", "store.lock.guard"]
        );
        assert_eq!(sorted_entry_names(&blobs_dir), expected_blobs);
        let loaded = AssetDb::load_revision(dir.path(), &new).unwrap();
        assert_eq!(loaded.get(id).unwrap().version, 2);
        assert_eq!(loaded.get(id).unwrap().payload.as_slice(), [2]);
    }
}
