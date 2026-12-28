//! Content-addressed `DerivedCache` with provenance tracking, advisory `.lock`
//! coordination, streaming large-blob ingestion, and journaled atomic crash recovery.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::codec::{
    DerivedEntrySnapshot, DerivedIndexSnapshot, ValidatedRkyvArchive, decode_rkyv_lz4_with_limit,
    encode_rkyv_lz4,
};
use crate::lock::{AdvisoryFileLock, LockPolicy, current_unix_ms};
use crate::sha256::{Sha256Hasher, sha256_hex, sha256_reader};
use crate::store::{
    atomic_write_file, ensure_not_symlink, io_err, parse_kv_tokens, parse_u64_field,
    percent_decode, percent_encode, require_field, validate_sha256_hex,
};
use crate::{AssetDbError, ProvenanceRecord};
use rkyv::api::high::{HighSerializer, HighValidator};
use rkyv::bytecheck::CheckBytes;
use rkyv::rancor::Error as RkyvError;
use rkyv::ser::allocator::ArenaHandle;
use rkyv::util::AlignedVec;
use rkyv::{Archive, Portable, Serialize};

const INDEX_FILE: &str = "index.txt";
const JOURNAL_FILE: &str = "journal.wal";
const BLOBS_DIR: &str = "blobs";
const CACHE_LOCK_FILE: &str = "cache.lock";
const CACHE_SCHEMA: &str = "bsdc-v1";

static CACHE_TX_SEQ: AtomicU64 = AtomicU64::new(1);

// A miss may run arbitrary computation outside the cache lock. One disposable
// ticket per miss lets invalidation cancel even a first-ever computation, without
// a permanent tombstone per source or an index format change.
struct PendingCompute(PathBuf);

impl PendingCompute {
    fn begin(root: &Path, source: &str) -> Result<Self, AssetDbError> {
        loop {
            let seq = CACHE_TX_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!(".pending.{source}.{}.{seq}", std::process::id()));
            match File::create_new(&path) {
                Ok(_) => return Ok(Self(path)),
                // A crashed process may have left a ticket under a reused PID.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io_err(&path, e)),
            }
        }
    }

    fn cancel(root: &Path, source: &str) -> Result<(), AssetDbError> {
        let prefix = format!(".pending.{source}.");
        for item in fs::read_dir(root).map_err(|e| io_err(root, e))? {
            let item = item.map_err(|e| io_err(root, e))?;
            let name = item.file_name();
            let Some((pid, seq)) = name
                .to_str()
                .and_then(|n| n.strip_prefix(&prefix))
                .and_then(|tail| tail.split_once('.'))
            else {
                continue;
            };
            if pid.parse::<u32>().is_err() || seq.parse::<u64>().is_err() {
                continue;
            }
            // Only our empty tickets are reserved. Preserve arbitrary neighbors.
            match item.metadata() {
                Ok(meta) if meta.is_file() && meta.len() == 0 => {}
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io_err(&item.path(), e)),
            }
            match fs::remove_file(item.path()) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_err(&item.path(), e)),
            }
        }
        Ok(())
    }
}

impl Drop for PendingCompute {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Content-addressed key for derived artifacts (`mipmaps`, `tangents`, `bvh_blob`, `baked_lut`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DerivedKey {
    pub source_sha256: String,
    pub transform_id: String,
    pub params_sha256: String,
}

impl DerivedKey {
    /// Construct a validated `DerivedKey`, hashing `canonical_params` into `params_sha256`.
    pub fn from_params(
        source_sha256: impl Into<String>,
        transform_id: impl Into<String>,
        canonical_params: &[u8],
    ) -> Result<Self, AssetDbError> {
        let key = Self {
            source_sha256: source_sha256.into(),
            transform_id: transform_id.into(),
            params_sha256: sha256_hex(canonical_params),
        };
        key.validate()?;
        Ok(key)
    }

    /// Construct a validated `DerivedKey` from explicit source and parameter SHA-256 hex digests.
    pub fn new(
        source_sha256: impl Into<String>,
        transform_id: impl Into<String>,
        params_sha256: impl Into<String>,
    ) -> Result<Self, AssetDbError> {
        let key = Self {
            source_sha256: source_sha256.into(),
            transform_id: transform_id.into(),
            params_sha256: params_sha256.into(),
        };
        key.validate()?;
        Ok(key)
    }

    /// Validate key fields before persistence or lookup.
    pub fn validate(&self) -> Result<(), AssetDbError> {
        validate_sha256_hex(&self.source_sha256, "DerivedKey.source_sha256")?;
        validate_sha256_hex(&self.params_sha256, "DerivedKey.params_sha256")?;
        if self.transform_id.trim().is_empty() {
            return Err(AssetDbError::InvalidKey(
                "DerivedKey.transform_id must not be empty".to_string(),
            ));
        }
        Ok(())
    }

    /// Deterministic 64-char SHA-256 identifier of the `(source, transform, params)` triple.
    pub fn cache_id(&self) -> String {
        let canonical = format!(
            "{}|{}|{}",
            self.source_sha256,
            percent_encode(&self.transform_id),
            self.params_sha256
        );
        sha256_hex(canonical.as_bytes())
    }
}

/// Stored metadata for a derived artifact in [`DerivedCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedEntry {
    pub key: DerivedKey,
    pub cache_id: String,
    pub artifact_sha256: String,
    pub size_bytes: u64,
    pub provenance: ProvenanceRecord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheHitStatus {
    Hit,
    MissComputed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedPutOutcome {
    pub entry: DerivedEntry,
    pub blob_deduplicated: bool,
    pub entry_replaced: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DerivedCacheStats {
    pub entry_count: usize,
    pub unique_blob_count: usize,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
    pub dedup_saved_bytes: u64,
    pub hit_count: u64,
    pub miss_count: u64,
    pub recovered_transactions: u64,
    pub rolled_back_transactions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GcReport {
    pub removed_blobs: usize,
    pub reclaimed_bytes: u64,
}

/// Persistent, content-addressed derived-asset cache with advisory `.lock` coordination,
/// streaming ingestion, deduplication across domains, and WAL crash recovery.
pub struct DerivedCache {
    root: PathBuf,
    entries: BTreeMap<String, DerivedEntry>,
    lock_policy: LockPolicy,
    hit_count: u64,
    miss_count: u64,
    recovered_transactions: u64,
    rolled_back_transactions: u64,
}

impl DerivedCache {
    /// Open or initialize a `DerivedCache` at `root`, acquiring the advisory lock and
    /// replaying or rolling back any interrupted write-ahead journal transactions.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, AssetDbError> {
        Self::open_with_policy(root, LockPolicy::default())
    }

    /// Open a `DerivedCache` with a custom [`LockPolicy`].
    pub fn open_with_policy(
        root: impl AsRef<Path>,
        lock_policy: LockPolicy,
    ) -> Result<Self, AssetDbError> {
        let root = root.as_ref().to_path_buf();
        let blobs_dir = root.join(BLOBS_DIR);
        fs::create_dir_all(&blobs_dir).map_err(|e| io_err(&blobs_dir, e))?;

        let _lock = AdvisoryFileLock::acquire(
            root.join(CACHE_LOCK_FILE),
            "derived-cache-open",
            lock_policy,
        )?;

        let mut cache = Self {
            root,
            entries: BTreeMap::new(),
            lock_policy,
            hit_count: 0,
            miss_count: 0,
            recovered_transactions: 0,
            rolled_back_transactions: 0,
        };

        cache.load_index_if_present()?;
        cache.recover_journal()?;
        Ok(cache)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Look up metadata in this handle's last snapshot. Payload reads refresh it.
    pub fn get_entry(&self, key: &DerivedKey) -> Result<Option<&DerivedEntry>, AssetDbError> {
        key.validate()?;
        Ok(self.entries.get(&key.cache_id()))
    }

    /// Look up and read the derived artifact bytes, failing closed on SHA-256 mismatch.
    pub fn get_bytes(&mut self, key: &DerivedKey) -> Result<Option<Vec<u8>>, AssetDbError> {
        key.validate()?;
        let _lock = self.lock_for_read()?;
        self.get_bytes_locked(key)
    }

    fn lock_for_read(&mut self) -> Result<AdvisoryFileLock, AssetDbError> {
        let lock = AdvisoryFileLock::acquire(
            self.root.join(CACHE_LOCK_FILE),
            "derived-cache-read",
            self.lock_policy,
        )?;
        self.entries.clear();
        self.load_index_if_present()?;
        let journal = self.root.join(JOURNAL_FILE);
        if journal.try_exists().map_err(|e| io_err(&journal, e))? {
            self.recover_journal()?;
        }
        Ok(lock)
    }

    fn get_bytes_locked(&mut self, key: &DerivedKey) -> Result<Option<Vec<u8>>, AssetDbError> {
        let cache_id = key.cache_id();
        let Some(entry) = self.entries.get(&cache_id).cloned() else {
            self.miss_count += 1;
            return Ok(None);
        };
        let blob_path = self.root.join(BLOBS_DIR).join(&entry.artifact_sha256);
        ensure_not_symlink(&blob_path)?;
        let bytes = fs::read(&blob_path).map_err(|e| io_err(&blob_path, e))?;
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != entry.artifact_sha256 {
            return Err(AssetDbError::HashMismatch {
                uri: format!("derived://{}/{}", key.transform_id, cache_id),
                expected: entry.artifact_sha256,
                actual: actual_sha,
            });
        }
        self.hit_count += 1;
        Ok(Some(bytes))
    }

    /// Open a streaming file handle to a verified derived blob without loading it all into memory.
    pub fn open_verified_reader(&mut self, key: &DerivedKey) -> Result<Option<File>, AssetDbError> {
        key.validate()?;
        let _lock = self.lock_for_read()?;
        let cache_id = key.cache_id();
        let Some(entry) = self.entries.get(&cache_id).cloned() else {
            self.miss_count += 1;
            return Ok(None);
        };
        let blob_path = self.root.join(BLOBS_DIR).join(&entry.artifact_sha256);
        ensure_not_symlink(&blob_path)?;
        let mut verify_file = File::open(&blob_path).map_err(|e| io_err(&blob_path, e))?;
        let (size, actual_sha) =
            sha256_reader(&mut verify_file).map_err(|e| io_err(&blob_path, e))?;
        if actual_sha != entry.artifact_sha256 {
            return Err(AssetDbError::HashMismatch {
                uri: format!("derived://{}/{}", key.transform_id, cache_id),
                expected: entry.artifact_sha256,
                actual: actual_sha,
            });
        }
        if size != entry.size_bytes {
            return Err(AssetDbError::CorruptStore(format!(
                "derived blob size mismatch for {}: expected {}, got {size}",
                entry.artifact_sha256, entry.size_bytes
            )));
        }
        self.hit_count += 1;
        verify_file.rewind().map_err(|e| io_err(&blob_path, e))?;
        Ok(Some(verify_file))
    }

    /// Store an in-memory derived artifact slice with provenance and journaled atomic recovery.
    pub fn put(
        &mut self,
        key: DerivedKey,
        payload: &[u8],
        provenance: ProvenanceRecord,
    ) -> Result<DerivedPutOutcome, AssetDbError> {
        let mut cursor = std::io::Cursor::new(payload);
        self.put_streaming(key, &mut cursor, provenance)
    }

    /// Stream a derived artifact from `reader` in 64 KiB chunks into content-addressed storage,
    /// deduplicating identical derived blobs across domains and guarding writes with a WAL + `.lock`.
    pub fn put_streaming<R: Read>(
        &mut self,
        key: DerivedKey,
        reader: &mut R,
        provenance: ProvenanceRecord,
    ) -> Result<DerivedPutOutcome, AssetDbError> {
        key.validate()?;
        validate_parents(&provenance)?;
        // Others go on with the cache while this one is written, however large it is.
        let staged = StagedBlob::write(&self.root.join(BLOBS_DIR), reader)?;
        let _lock = AdvisoryFileLock::acquire(
            self.root.join(CACHE_LOCK_FILE),
            "derived-cache-put",
            self.lock_policy,
        )?;
        self.refresh_from_disk_locked()?;
        self.publish_locked(key, staged, provenance)
    }

    fn publish_locked(
        &mut self,
        key: DerivedKey,
        mut staged: StagedBlob,
        provenance: ProvenanceRecord,
    ) -> Result<DerivedPutOutcome, AssetDbError> {
        let blobs_dir = self.root.join(BLOBS_DIR);
        let tx_id = staged.id.clone();
        let tmp_name = staged.name.clone();
        let (size_bytes, artifact_sha256) = (staged.size, staged.sha256.clone());

        let cache_id = key.cache_id();
        let entry = DerivedEntry {
            key,
            cache_id: cache_id.clone(),
            artifact_sha256: artifact_sha256.clone(),
            size_bytes,
            provenance,
        };

        // Write-ahead journal: stage entry before COMMIT, then commit with checksum.
        let journal_path = self.root.join(JOURNAL_FILE);
        let entry_line = encode_entry_line(&entry);
        let tx_body = format!(
            "BEGIN tx={tx_id}\nSTAGE_BLOB tx={tx_id} sha256={artifact_sha256} tmp={tmp_name} size={size_bytes}\nPUT_ENTRY {entry_line}\n"
        );
        let tx_sha = sha256_hex(tx_body.as_bytes());
        let full_wal = format!("{tx_body}COMMIT tx={tx_id} tx_sha256={tx_sha}\n");
        atomic_write_file(&journal_path, full_wal.as_bytes())?;
        // From here on the journal answers for the file, also when something fails.
        staged.hand_over();

        // Promote staged blob (deduplicating if valid target blob already exists).
        let blob_deduplicated =
            promote_staged_blob(&blobs_dir, &tmp_name, &artifact_sha256, size_bytes)?;

        let entry_replaced = self.entries.insert(cache_id, entry.clone()).is_some();
        self.write_index_locked()?;
        clear_journal(&journal_path)?;

        Ok(DerivedPutOutcome {
            entry,
            blob_deduplicated,
            entry_replaced,
        })
    }

    /// Compute outside the cache lock on a miss. A concurrent publication wins,
    /// and source invalidation cancels outstanding work with InvalidKey.
    pub fn get_or_compute<F>(
        &mut self,
        key: DerivedKey,
        provenance: ProvenanceRecord,
        compute: F,
    ) -> Result<(Vec<u8>, CacheHitStatus), AssetDbError>
    where
        F: FnOnce() -> Result<Vec<u8>, AssetDbError>,
    {
        key.validate()?;
        let ticket = {
            let _lock = self.lock_for_read()?;
            if let Some(bytes) = self.get_bytes_locked(&key)? {
                return Ok((bytes, CacheHitStatus::Hit));
            }
            PendingCompute::begin(&self.root, &key.source_sha256)?
        };
        let computed = compute()?;
        validate_parents(&provenance)?;
        let staged = StagedBlob::write(&self.root.join(BLOBS_DIR), &mut computed.as_slice())?;
        let _lock = self.lock_for_read()?;
        if self.entries.contains_key(&key.cache_id())
            && let Some(bytes) = self.get_bytes_locked(&key)?
        {
            return Ok((bytes, CacheHitStatus::Hit));
        }
        if !ticket.0.try_exists().map_err(|e| io_err(&ticket.0, e))? {
            return Err(AssetDbError::InvalidKey(
                "source invalidated during computation".into(),
            ));
        }
        self.publish_locked(key, staged, provenance)?;
        Ok((computed, CacheHitStatus::MissComputed))
    }

    /// Invalidate all derived entries referencing `source_sha256` and flush the index atomically.
    pub fn invalidate_source(&mut self, source_sha256: &str) -> Result<usize, AssetDbError> {
        validate_sha256_hex(source_sha256, "invalidate_source")?;
        let _lock = AdvisoryFileLock::acquire(
            self.root.join(CACHE_LOCK_FILE),
            "derived-cache-invalidate",
            self.lock_policy,
        )?;
        self.refresh_from_disk_locked()?;
        PendingCompute::cancel(&self.root, source_sha256)?;
        let before = self.entries.len();
        self.entries
            .retain(|_, entry| entry.key.source_sha256 != source_sha256);
        let removed = before - self.entries.len();
        if removed > 0 {
            self.write_index_locked()?;
        }
        Ok(removed)
    }

    /// Remove blob files not referenced by any current entry in the index.
    pub fn gc_unreferenced_blobs(&mut self) -> Result<GcReport, AssetDbError> {
        let _lock = AdvisoryFileLock::acquire(
            self.root.join(CACHE_LOCK_FILE),
            "derived-cache-gc",
            self.lock_policy,
        )?;
        self.refresh_from_disk_locked()?;
        let referenced: BTreeSet<&str> = self
            .entries
            .values()
            .map(|e| e.artifact_sha256.as_str())
            .collect();
        let blobs_dir = self.root.join(BLOBS_DIR);
        let mut report = GcReport::default();
        if !blobs_dir.exists() {
            return Ok(report);
        }
        for item in fs::read_dir(&blobs_dir).map_err(|e| io_err(&blobs_dir, e))? {
            let item = item.map_err(|e| io_err(&blobs_dir, e))?;
            let path = item.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let staged = name.starts_with(".tmp.");
            if (staged && is_abandoned(&path)?) || (!staged && !referenced.contains(name)) {
                let len = item.metadata().map(|m| m.len()).unwrap_or(0);
                if path.is_file() {
                    fs::remove_file(&path).map_err(|e| io_err(&path, e))?;
                    report.removed_blobs += 1;
                    report.reclaimed_bytes += len;
                }
            }
        }
        Ok(report)
    }

    /// Compute storage deduplication and hit/miss statistics.
    pub fn stats(&self) -> DerivedCacheStats {
        let mut unique_blobs: BTreeMap<&str, u64> = BTreeMap::new();
        let mut logical_bytes = 0u64;
        for entry in self.entries.values() {
            logical_bytes += entry.size_bytes;
            unique_blobs
                .entry(entry.artifact_sha256.as_str())
                .or_insert(entry.size_bytes);
        }
        let physical_bytes: u64 = unique_blobs.values().sum();
        DerivedCacheStats {
            entry_count: self.entries.len(),
            unique_blob_count: unique_blobs.len(),
            logical_bytes,
            physical_bytes,
            dedup_saved_bytes: logical_bytes.saturating_sub(physical_bytes),
            hit_count: self.hit_count,
            miss_count: self.miss_count,
            recovered_transactions: self.recovered_transactions,
            rolled_back_transactions: self.rolled_back_transactions,
        }
    }

    pub fn entries(&self) -> impl Iterator<Item = &DerivedEntry> {
        self.entries.values()
    }

    /// Serializes and stores a typed `rkyv` + `lz4_flex` derived artifact under `key`.
    pub fn put_rkyv_lz4<T>(
        &mut self,
        key: DerivedKey,
        value: &T,
        provenance: ProvenanceRecord,
    ) -> Result<DerivedPutOutcome, AssetDbError>
    where
        T: for<'a> Serialize<HighSerializer<AlignedVec, ArenaHandle<'a>, RkyvError>>,
    {
        let encoded = encode_rkyv_lz4(value)?;
        self.put(key, &encoded, provenance)
    }

    /// Reads, SHA-256 verifies, decompresses (guarded by `max_decompressed_bytes`),
    /// and `bytecheck`-validates a `bsdc-rkyv-lz4` derived artifact for zero-copy access.
    pub fn get_rkyv_lz4<T>(
        &mut self,
        key: &DerivedKey,
        max_decompressed_bytes: usize,
    ) -> Result<Option<ValidatedRkyvArchive<T>>, AssetDbError>
    where
        T: Archive,
        T::Archived: Portable + for<'a> CheckBytes<HighValidator<'a, RkyvError>>,
    {
        let Some(bytes) = self.get_bytes(key)? else {
            return Ok(None);
        };
        let archive = decode_rkyv_lz4_with_limit::<T>(&bytes, max_decompressed_bytes)?;
        Ok(Some(archive))
    }

    /// Atomically saves a `bsdc-rkyv-lz4` snapshot of the cache index to `path`.
    pub fn save_index_rkyv_lz4(&self, path: &Path) -> Result<(), AssetDbError> {
        let snap = DerivedIndexSnapshot {
            entries: self
                .entries
                .values()
                .map(DerivedEntrySnapshot::from_entry)
                .collect(),
        };
        let encoded = encode_rkyv_lz4(&snap)?;
        atomic_write_file(path, &encoded)
    }

    /// Loads and validates a `bsdc-rkyv-lz4` index snapshot from `path`.
    pub fn load_index_rkyv_lz4(
        path: &Path,
        max_decompressed_bytes: usize,
    ) -> Result<Vec<DerivedEntry>, AssetDbError> {
        ensure_not_symlink(path)?;
        let bytes = fs::read(path).map_err(|e| io_err(path, e))?;
        let archive =
            decode_rkyv_lz4_with_limit::<DerivedIndexSnapshot>(&bytes, max_decompressed_bytes)?;
        let snap = archive.deserialize()?;
        snap.entries
            .into_iter()
            .map(DerivedEntrySnapshot::into_entry)
            .collect()
    }

    fn refresh_from_disk_locked(&mut self) -> Result<(), AssetDbError> {
        self.entries.clear();
        self.load_index_if_present()?;
        self.recover_journal()?;
        Ok(())
    }

    fn load_index_if_present(&mut self) -> Result<(), AssetDbError> {
        let index_path = self.root.join(INDEX_FILE);
        if !index_path
            .try_exists()
            .map_err(|e| io_err(&index_path, e))?
        {
            return Ok(());
        }
        ensure_not_symlink(&index_path)?;
        let text = fs::read_to_string(&index_path).map_err(|e| io_err(&index_path, e))?;
        let trimmed_end = text.strip_suffix('\n').ok_or_else(|| {
            AssetDbError::CorruptStore("derived index missing trailing newline".into())
        })?;
        let split_idx = trimmed_end.rfind('\n').map(|idx| idx + 1).unwrap_or(0);
        let body = &text[..split_idx];
        let trailer = &trimmed_end[split_idx..];
        let expected_sha = trailer.strip_prefix("index_sha256=").ok_or_else(|| {
            AssetDbError::CorruptStore("derived index missing index_sha256 trailer".into())
        })?;
        validate_sha256_hex(expected_sha, INDEX_FILE)?;
        let actual_sha = sha256_hex(body.as_bytes());
        if actual_sha != expected_sha {
            return Err(AssetDbError::HashMismatch {
                uri: INDEX_FILE.to_string(),
                expected: expected_sha.to_string(),
                actual: actual_sha,
            });
        }

        let trimmed_body = body.strip_suffix('\n').ok_or_else(|| {
            AssetDbError::CorruptStore("derived index body missing newline".into())
        })?;
        let mut lines = trimmed_body.split('\n');
        let schema_line = lines
            .next()
            .ok_or_else(|| AssetDbError::CorruptStore("missing derived schema line".into()))?;
        if schema_line != format!("schema={CACHE_SCHEMA}") {
            return Err(AssetDbError::CorruptStore(format!(
                "unsupported derived cache schema '{schema_line}'"
            )));
        }

        for raw in lines {
            if raw.is_empty() {
                continue;
            }
            let rest = raw.strip_prefix("entry ").ok_or_else(|| {
                AssetDbError::CorruptStore(format!("unexpected derived index line '{raw}'"))
            })?;
            let entry = decode_entry_line(rest)?;
            self.entries.insert(entry.cache_id.clone(), entry);
        }
        Ok(())
    }

    fn write_index_locked(&self) -> Result<(), AssetDbError> {
        let mut body = String::new();
        body.push_str(&format!("schema={CACHE_SCHEMA}\n"));
        for entry in self.entries.values() {
            body.push_str(&format!("entry {}\n", encode_entry_line(entry)));
        }
        let digest = sha256_hex(body.as_bytes());
        body.push_str(&format!("index_sha256={digest}\n"));
        atomic_write_file(&self.root.join(INDEX_FILE), body.as_bytes())
    }

    fn recover_journal(&mut self) -> Result<(), AssetDbError> {
        let journal_path = self.root.join(JOURNAL_FILE);
        let blobs_dir = self.root.join(BLOBS_DIR);
        if !journal_path
            .try_exists()
            .map_err(|e| io_err(&journal_path, e))?
        {
            cleanup_temp_blobs(&blobs_dir)?;
            return Ok(());
        }
        ensure_not_symlink(&journal_path)?;
        let raw = fs::read_to_string(&journal_path).map_err(|e| io_err(&journal_path, e))?;
        if raw.trim().is_empty() {
            clear_journal(&journal_path)?;
            cleanup_temp_blobs(&blobs_dir)?;
            return Ok(());
        }

        // Parse transaction blocks: only transactions with valid COMMIT + tx_sha256 are replayed;
        // interrupted / uncommitted transactions are rolled back safely.
        let mut cur_tx: Option<String> = None;
        let mut body_accum = String::new();
        let mut staged: Vec<(String, String, u64)> = Vec::new();
        let mut pending_entries: Vec<DerivedEntry> = Vec::new();
        let mut index_dirty = false;

        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("BEGIN ") {
                if cur_tx.is_some() {
                    self.rolled_back_transactions += 1;
                }
                let fields = parse_kv_tokens(rest)?;
                let tx = require_field(&fields, "tx")?.to_string();
                cur_tx = Some(tx);
                body_accum.clear();
                body_accum.push_str(line);
                body_accum.push('\n');
                staged.clear();
                pending_entries.clear();
            } else if let Some(rest) = line.strip_prefix("STAGE_BLOB ") {
                let fields = parse_kv_tokens(rest)?;
                let sha = require_field(&fields, "sha256")?.to_string();
                validate_sha256_hex(&sha, "journal STAGE_BLOB")?;
                let tmp = require_field(&fields, "tmp")?.to_string();
                let size = parse_u64_field(&fields, "size")?;
                staged.push((tmp, sha, size));
                body_accum.push_str(line);
                body_accum.push('\n');
            } else if let Some(rest) = line.strip_prefix("PUT_ENTRY ") {
                let entry = decode_entry_line(rest)?;
                pending_entries.push(entry);
                body_accum.push_str(line);
                body_accum.push('\n');
            } else if let Some(rest) = line.strip_prefix("COMMIT ") {
                let fields = parse_kv_tokens(rest)?;
                let tx = require_field(&fields, "tx")?;
                let expected_sha = require_field(&fields, "tx_sha256")?;
                validate_sha256_hex(expected_sha, "journal COMMIT")?;
                let actual_sha = sha256_hex(body_accum.as_bytes());
                if cur_tx.as_deref() == Some(tx) && actual_sha == expected_sha {
                    for (tmp_name, blob_sha, size) in staged.drain(..) {
                        let tmp_path = blobs_dir.join(&tmp_name);
                        let target_path = blobs_dir.join(&blob_sha);
                        if tmp_path.exists() {
                            promote_staged_blob(&blobs_dir, &tmp_name, &blob_sha, size)?;
                        } else if !target_path.exists() {
                            return Err(AssetDbError::JournalCorrupt(format!(
                                "committed tx {tx} missing staged/target blob {blob_sha}"
                            )));
                        }
                    }
                    for entry in pending_entries.drain(..) {
                        self.entries.insert(entry.cache_id.clone(), entry);
                    }
                    self.recovered_transactions += 1;
                    index_dirty = true;
                } else {
                    self.rolled_back_transactions += 1;
                }
                cur_tx = None;
                body_accum.clear();
                staged.clear();
                pending_entries.clear();
            } else if !line.trim().is_empty() {
                // Truncated or partial trailing line from mid-write crash -> roll back current tx.
                if cur_tx.is_some() {
                    self.rolled_back_transactions += 1;
                    cur_tx = None;
                }
                break;
            }
        }

        if cur_tx.is_some() {
            self.rolled_back_transactions += 1;
        }

        if index_dirty {
            self.write_index_locked()?;
        }
        cleanup_temp_blobs(&blobs_dir)?;
        clear_journal(&journal_path)?;
        Ok(())
    }
}

fn promote_staged_blob(
    blobs_dir: &Path,
    tmp_name: &str,
    artifact_sha256: &str,
    expected_size: u64,
) -> Result<bool, AssetDbError> {
    let tmp_path = blobs_dir.join(tmp_name);
    let target_path = blobs_dir.join(artifact_sha256);

    if let Ok(meta) = fs::symlink_metadata(&target_path) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&tmp_path);
            return Err(AssetDbError::CorruptStore(format!(
                "refusing symlink blob {}",
                target_path.display()
            )));
        }
        if meta.is_file() && meta.len() == expected_size {
            let mut existing = File::open(&target_path).map_err(|e| io_err(&target_path, e))?;
            let (_, actual_sha) =
                sha256_reader(&mut existing).map_err(|e| io_err(&target_path, e))?;
            if actual_sha == artifact_sha256 {
                let _ = fs::remove_file(&tmp_path);
                return Ok(true);
            }
        }
    }

    fs::rename(&tmp_path, &target_path).map_err(|e| io_err(&target_path, e))?;
    Ok(false)
}

fn cleanup_temp_blobs(blobs_dir: &Path) -> Result<(), AssetDbError> {
    if !blobs_dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(blobs_dir).map_err(|e| io_err(blobs_dir, e))? {
        let entry = entry.map_err(|e| io_err(blobs_dir, e))?;
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with(".tmp.")
            && path.is_file()
            && is_abandoned(&path)?
        {
            remove_if_there(&path)?;
        }
    }
    Ok(())
}

fn validate_parents(provenance: &ProvenanceRecord) -> Result<(), AssetDbError> {
    for parent in &provenance.parent_hashes {
        validate_sha256_hex(parent, "ProvenanceRecord.parent_hashes")?;
    }
    Ok(())
}

/// A file that is being written, before the cache is locked to take it in. Its writer keeps it locked, so that
/// those who clean up can tell it from what a crash left behind.
struct StagedBlob {
    id: String,
    name: String,
    path: PathBuf,
    size: u64,
    sha256: String,
    /// Until the journal answers for it.
    held: Option<File>,
}

impl StagedBlob {
    fn write<R: Read>(blobs_dir: &Path, reader: &mut R) -> Result<Self, AssetDbError> {
        let mut staged = Self::begin(blobs_dir)?;
        let Self { path, held, .. } = &mut staged;
        let file = held.as_mut().expect("held since it began");
        let mut hasher = Sha256Hasher::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let n = reader.read(&mut buf).map_err(|e| io_err(path, e))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| io_err(path, e))?;
            hasher.update(&buf[..n]);
            size += n as u64;
        }
        file.sync_all().map_err(|e| io_err(path, e))?;
        staged.size = size;
        staged.sha256 = hasher.finalize_hex();
        Ok(staged)
    }

    fn begin(blobs_dir: &Path) -> Result<Self, AssetDbError> {
        loop {
            let seq = CACHE_TX_SEQ.fetch_add(1, Ordering::Relaxed);
            let id = format!("{}-{seq}", std::process::id());
            let name = format!(".tmp.derived.{id}");
            let path = blobs_dir.join(&name);
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| io_err(&path, e))?;
            // Somebody who cleans up can take it for abandoned between these two steps.
            let locked = match file.try_lock() {
                Ok(()) => true,
                Err(TryLockError::WouldBlock) => false,
                Err(TryLockError::Error(e)) => return Err(io_err(&path, e)),
            };
            if locked && path.try_exists().map_err(|e| io_err(&path, e))? {
                return Ok(Self {
                    id,
                    name,
                    path,
                    size: 0,
                    sha256: String::new(),
                    held: Some(file),
                });
            }
        }
    }

    fn hand_over(&mut self) {
        self.held = None;
    }
}

impl Drop for StagedBlob {
    fn drop(&mut self) {
        if self.held.take().is_some() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Nobody is writing it any more.
fn is_abandoned(path: &Path) -> Result<bool, AssetDbError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io_err(path, e)),
    };
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(io_err(path, e)),
    }
}

fn remove_if_there(path: &Path) -> Result<(), AssetDbError> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(io_err(path, e)),
        _ => Ok(()),
    }
}

fn clear_journal(journal_path: &Path) -> Result<(), AssetDbError> {
    remove_if_there(journal_path)
}

fn encode_entry_line(entry: &DerivedEntry) -> String {
    let parents = entry.provenance.parent_hashes.join(",");
    let params_pairs: Vec<String> = entry
        .provenance
        .params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect();
    let params_joined = params_pairs.join("&");

    format!(
        "cache_id={} src={} transform={} params_sha={} artifact={} size={} tool={} ver={} prov_transform={} ts={} parents={} prov_params={}",
        entry.cache_id,
        entry.key.source_sha256,
        percent_encode(&entry.key.transform_id),
        entry.key.params_sha256,
        entry.artifact_sha256,
        entry.size_bytes,
        percent_encode(&entry.provenance.creator_tool),
        percent_encode(&entry.provenance.creator_version),
        percent_encode(&entry.provenance.transform_id),
        entry.provenance.timestamp_unix_ms,
        percent_encode(&parents),
        percent_encode(&params_joined),
    )
}

fn decode_entry_line(line: &str) -> Result<DerivedEntry, AssetDbError> {
    let fields = parse_kv_tokens(line)?;
    let cache_id = require_field(&fields, "cache_id")?.to_string();
    validate_sha256_hex(&cache_id, "DerivedEntry.cache_id")?;
    let source_sha256 = require_field(&fields, "src")?.to_string();
    let transform_id = percent_decode(require_field(&fields, "transform")?)?;
    let params_sha256 = require_field(&fields, "params_sha")?.to_string();
    let key = DerivedKey::new(source_sha256, transform_id, params_sha256)?;
    if key.cache_id() != cache_id {
        return Err(AssetDbError::CorruptStore(format!(
            "derived entry cache_id mismatch: expected {}, got {cache_id}",
            key.cache_id()
        )));
    }

    let artifact_sha256 = require_field(&fields, "artifact")?.to_string();
    validate_sha256_hex(&artifact_sha256, "DerivedEntry.artifact_sha256")?;
    let size_bytes = parse_u64_field(&fields, "size")?;
    let creator_tool = percent_decode(require_field(&fields, "tool")?)?;
    let creator_version = percent_decode(require_field(&fields, "ver")?)?;
    let prov_transform = percent_decode(require_field(&fields, "prov_transform")?)?;
    let ts_raw = require_field(&fields, "ts")?;
    let timestamp_unix_ms = ts_raw
        .parse::<u128>()
        .map_err(|_| AssetDbError::CorruptStore(format!("invalid prov timestamp '{ts_raw}'")))?;

    let parents_raw = percent_decode(require_field(&fields, "parents")?)?;
    let mut parent_hashes = Vec::new();
    if !parents_raw.is_empty() {
        for h in parents_raw.split(',') {
            validate_sha256_hex(h, "DerivedEntry.parents")?;
            parent_hashes.push(h.to_string());
        }
    }

    let params_raw = percent_decode(require_field(&fields, "prov_params")?)?;
    let mut params = BTreeMap::new();
    if !params_raw.is_empty() {
        for pair in params_raw.split('&') {
            let (ek, ev) = pair.split_once('=').ok_or_else(|| {
                AssetDbError::CorruptStore(format!("malformed prov_params pair '{pair}'"))
            })?;
            params.insert(percent_decode(ek)?, percent_decode(ev)?);
        }
    }

    Ok(DerivedEntry {
        key,
        cache_id,
        artifact_sha256,
        size_bytes,
        provenance: ProvenanceRecord {
            creator_tool,
            creator_version,
            parent_hashes,
            params,
            transform_id: prov_transform,
            timestamp_unix_ms,
        },
    })
}

/// Helper returning current UNIX epoch milliseconds for provenance records.
pub fn now_unix_ms() -> u128 {
    current_unix_ms()
}
