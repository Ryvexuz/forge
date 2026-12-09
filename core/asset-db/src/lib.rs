//! Unified versioned asset database (`core/asset-db`, Node 5.1).

mod cache;
mod lock;
mod sha256;
mod store;
mod watcher;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

pub use cache::{
    CacheHitStatus, DerivedCache, DerivedCacheStats, DerivedEntry, DerivedKey, DerivedPutOutcome,
    GcReport, now_unix_ms,
};
pub use lock::{AdvisoryFileLock, LockPolicy};
pub use sha256::{Sha256Hasher, sha256, sha256_hex, sha256_reader};
pub use watcher::{
    AssetWatcher, WatchChange, WatchChangeKind, WatchChangeSet, WatchedFileState, WatcherConfig,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubscriberId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetKind {
    Texture,
    Mesh,
    Material,
    BrepPart,
    Scene,
    Script,
    Audio,
    Generic,
}

impl AssetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Texture => "texture",
            Self::Mesh => "mesh",
            Self::Material => "material",
            Self::BrepPart => "brep_part",
            Self::Scene => "scene",
            Self::Script => "script",
            Self::Audio => "audio",
            Self::Generic => "generic",
        }
    }
}

impl fmt::Display for AssetKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AssetKind {
    type Err = AssetDbError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "texture" => Ok(Self::Texture),
            "mesh" => Ok(Self::Mesh),
            "material" => Ok(Self::Material),
            "brep_part" | "breppart" => Ok(Self::BrepPart),
            "scene" => Ok(Self::Scene),
            "script" => Ok(Self::Script),
            "audio" => Ok(Self::Audio),
            "generic" => Ok(Self::Generic),
            other => Err(AssetDbError::CorruptStore(format!(
                "unknown asset kind '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetRecord {
    pub id: AssetId,
    pub uri: String,
    pub kind: AssetKind,
    pub version: u64,
    pub content_hash: u64,
    pub payload: Arc<Vec<u8>>,
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetEvent {
    pub id: AssetId,
    pub uri: String,
    pub kind: AssetKind,
    pub version: u64,
    pub content_hash: u64,
    pub is_transitive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceRecord {
    pub creator_tool: String,
    pub creator_version: String,
    pub parent_hashes: Vec<String>,
    pub params: BTreeMap<String, String>,
    pub transform_id: String,
    pub timestamp_unix_ms: u128,
}

impl ProvenanceRecord {
    pub fn new(
        creator_tool: impl Into<String>,
        creator_version: impl Into<String>,
        transform_id: impl Into<String>,
        parent_hashes: Vec<String>,
        params: BTreeMap<String, String>,
    ) -> Self {
        Self {
            creator_tool: creator_tool.into(),
            creator_version: creator_version.into(),
            parent_hashes,
            params,
            transform_id: transform_id.into(),
            timestamp_unix_ms: lock::current_unix_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetDbError {
    NotFound(String),
    DuplicateUri(String),
    CycleDetected { from: AssetId, to: AssetId },
    MigrationError(String),
    Io { path: PathBuf, message: String },
    CorruptStore(String),
    HashMismatch {
        uri: String,
        expected: String,
        actual: String,
    },
    LockContention { path: PathBuf, holder: String },
    JournalCorrupt(String),
    InvalidKey(String),
}

impl fmt::Display for AssetDbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(s) => write!(f, "asset not found: {s}"),
            Self::DuplicateUri(u) => write!(f, "duplicate asset uri: {u}"),
            Self::CycleDetected { from, to } => {
                write!(f, "dependency cycle detected adding {:?} -> {:?}", from, to)
            }
            Self::MigrationError(m) => write!(f, "schema migration failed: {m}"),
            Self::Io { path, message } => {
                write!(f, "asset store I/O error at {}: {message}", path.display())
            }
            Self::CorruptStore(msg) => write!(f, "corrupt asset store: {msg}"),
            Self::HashMismatch {
                uri,
                expected,
                actual,
            } => write!(
                f,
                "content hash mismatch for '{uri}': expected {expected}, got {actual}"
            ),
            Self::LockContention { path, holder } => write!(
                f,
                "advisory lock contention at {} (held by {holder})",
                path.display()
            ),
            Self::JournalCorrupt(msg) => write!(f, "corrupt write-ahead journal: {msg}"),
            Self::InvalidKey(msg) => write!(f, "invalid cache key: {msg}"),
        }
    }
}

impl std::error::Error for AssetDbError {}

struct Subscriber {
    name: String,
    kind_filter: Option<AssetKind>,
    queue: VecDeque<AssetEvent>,
}

#[derive(Default)]
pub struct AssetDb {
    next_id: u64,
    records: BTreeMap<AssetId, AssetRecord>,
    by_uri: HashMap<String, AssetId>,
    /// Forward edges: `asset -> set of assets it depends on`.
    deps: BTreeMap<AssetId, BTreeSet<AssetId>>,
    /// Reverse edges: `dependency -> set of dependents`.
    rev_deps: BTreeMap<AssetId, BTreeSet<AssetId>>,
    /// Optional provenance metadata per asset record.
    provenance: BTreeMap<AssetId, ProvenanceRecord>,
    subscribers: Vec<Subscriber>,
}

impl AssetDb {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    pub fn upsert(
        &mut self,
        uri: impl Into<String>,
        kind: AssetKind,
        payload: Vec<u8>,
        metadata: BTreeMap<String, String>,
    ) -> AssetId {
        let uri_str = uri.into();
        let hash = fnv1a_64(&payload);
        let shared = Arc::new(payload);

        if let Some(&id) = self.by_uri.get(&uri_str) {
            let rec = self.records.get_mut(&id).expect("indexed record");
            if rec.content_hash == hash && rec.kind == kind && rec.metadata == metadata {
                return id;
            }
            rec.kind = kind;
            rec.version += 1;
            rec.content_hash = hash;
            rec.payload = shared;
            rec.metadata = metadata;
            let version = rec.version;
            self.emit_change(id, &uri_str, kind, version, hash);
            return id;
        }

        let id = AssetId(self.next_id);
        self.next_id += 1;
        let rec = AssetRecord {
            id,
            uri: uri_str.clone(),
            kind,
            version: 1,
            content_hash: hash,
            payload: shared,
            metadata,
        };
        self.records.insert(id, rec);
        self.by_uri.insert(uri_str.clone(), id);
        self.emit_change(id, &uri_str, kind, 1, hash);
        id
    }

    pub fn get(&self, id: AssetId) -> Option<&AssetRecord> {
        self.records.get(&id)
    }

    pub fn get_by_uri(&self, uri: &str) -> Option<&AssetRecord> {
        self.by_uri.get(uri).and_then(|id| self.records.get(id))
    }

    pub fn set_provenance(
        &mut self,
        id: AssetId,
        provenance: ProvenanceRecord,
    ) -> Result<(), AssetDbError> {
        if !self.records.contains_key(&id) {
            return Err(AssetDbError::NotFound(format!("{id:?}")));
        }
        for parent in &provenance.parent_hashes {
            store::validate_sha256_hex(parent, "AssetDb provenance parent")?;
        }
        self.provenance.insert(id, provenance);
        Ok(())
    }

    pub fn provenance(&self, id: AssetId) -> Option<&ProvenanceRecord> {
        self.provenance.get(&id)
    }

    pub fn remove_by_uri(&mut self, uri: &str) -> Option<AssetRecord> {
        let id = self.by_uri.remove(uri)?;
        let rec = self.records.remove(&id)?;
        self.emit_change(id, uri, rec.kind, rec.version, rec.content_hash);
        if let Some(targets) = self.deps.remove(&id) {
            for target in targets {
                if let Some(rev) = self.rev_deps.get_mut(&target) {
                    rev.remove(&id);
                }
            }
        }
        if let Some(dependents) = self.rev_deps.remove(&id) {
            for dep in dependents {
                if let Some(fwd) = self.deps.get_mut(&dep) {
                    fwd.remove(&id);
                }
            }
        }
        self.provenance.remove(&id);
        Some(rec)
    }

    pub fn subscribe(&mut self, name: impl Into<String>, kind_filter: Option<AssetKind>) -> SubscriberId {
        let sid = SubscriberId(self.subscribers.len());
        self.subscribers.push(Subscriber {
            name: name.into(),
            kind_filter,
            queue: VecDeque::new(),
        });
        sid
    }

    pub fn subscriber_name(&self, sid: SubscriberId) -> Option<&str> {
        self.subscribers.get(sid.0).map(|s| s.name.as_str())
    }

    pub fn drain_events(&mut self, sid: SubscriberId) -> Vec<AssetEvent> {
        self.subscribers
            .get_mut(sid.0)
            .map(|s| s.queue.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn add_dependency(
        &mut self,
        dependent: AssetId,
        depends_on: AssetId,
    ) -> Result<(), AssetDbError> {
        if !self.records.contains_key(&dependent) {
            return Err(AssetDbError::NotFound(format!("{dependent:?}")));
        }
        if !self.records.contains_key(&depends_on) {
            return Err(AssetDbError::NotFound(format!("{depends_on:?}")));
        }
        if dependent == depends_on || self.reaches(depends_on, dependent) {
            return Err(AssetDbError::CycleDetected {
                from: dependent,
                to: depends_on,
            });
        }
        self.deps.entry(dependent).or_default().insert(depends_on);
        self.rev_deps.entry(depends_on).or_default().insert(dependent);
        Ok(())
    }

    pub fn transitive_dependents(&self, root: AssetId) -> Vec<AssetId> {
        let mut seen = BTreeSet::new();
        let mut q = VecDeque::new();
        if let Some(direct) = self.rev_deps.get(&root) {
            for &d in direct {
                if seen.insert(d) {
                    q.push_back(d);
                }
            }
        }
        while let Some(cur) = q.pop_front() {
            if let Some(nexts) = self.rev_deps.get(&cur) {
                for &d in nexts {
                    if seen.insert(d) {
                        q.push_back(d);
                    }
                }
            }
        }
        seen.into_iter().collect()
    }

    pub fn asset_count(&self) -> usize {
        self.records.len()
    }

    pub fn records(&self) -> impl Iterator<Item = &AssetRecord> {
        self.records.values()
    }

    pub fn dependencies(&self, id: AssetId) -> Vec<AssetId> {
        self.deps
            .get(&id)
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default()
    }

    pub fn dependents(&self, id: AssetId) -> Vec<AssetId> {
        self.rev_deps
            .get(&id)
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Persist all records, metadata, dependency edges, and content-addressed blobs to `dir`.
    pub fn save_to_dir(&self, dir: &Path) -> Result<(), AssetDbError> {
        store::save_db_to_dir(self, dir)
    }

    /// Load an `AssetDb` from `dir`, verifying manifest integrity and FNV/SHA-256 blob hashes.
    pub fn load_from_dir(dir: &Path) -> Result<Self, AssetDbError> {
        store::load_db_from_dir(dir)
    }

    fn reaches(&self, start: AssetId, target: AssetId) -> bool {
        let mut visited = BTreeSet::new();
        let mut stack = vec![start];
        while let Some(cur) = stack.pop() {
            if cur == target {
                return true;
            }
            if !visited.insert(cur) {
                continue;
            }
            if let Some(nexts) = self.deps.get(&cur) {
                for &n in nexts {
                    stack.push(n);
                }
            }
        }
        false
    }

    fn emit_change(&mut self, id: AssetId, uri: &str, kind: AssetKind, version: u64, hash: u64) {
        let primary = AssetEvent {
            id,
            uri: uri.to_string(),
            kind,
            version,
            content_hash: hash,
            is_transitive: false,
        };
        let dependents = self.transitive_dependents(id);
        let mut dep_events = Vec::with_capacity(dependents.len());
        for dep_id in dependents {
            if let Some(rec) = self.records.get(&dep_id) {
                dep_events.push(AssetEvent {
                    id: rec.id,
                    uri: rec.uri.clone(),
                    kind: rec.kind,
                    version: rec.version,
                    content_hash: rec.content_hash,
                    is_transitive: true,
                });
            }
        }

        for sub in &mut self.subscribers {
            if sub.kind_filter.is_none_or(|k| k == primary.kind) {
                sub.queue.push_back(primary.clone());
            }
            for ev in &dep_events {
                if sub.kind_filter.is_none_or(|k| k == ev.kind) {
                    sub.queue.push_back(ev.clone());
                }
            }
        }
    }
}

pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Canonical schema migration from `asset-manifest v1` to `asset-manifest v2`.
pub fn migrate_manifest_v1_to_v2(text: &str) -> Result<String, AssetDbError> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let header = lines
        .next()
        .ok_or_else(|| AssetDbError::MigrationError("empty manifest".to_string()))?;
    if header == "schema=v2" {
        return Ok(text.trim().to_string());
    }
    if header != "schema=v1" {
        return Err(AssetDbError::MigrationError(format!(
            "unsupported schema header '{header}'"
        )));
    }

    let mut entries: Vec<(String, String, u64)> = Vec::new();
    for line in lines {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 3 {
            return Err(AssetDbError::MigrationError(format!(
                "invalid v1 record line '{line}'"
            )));
        }
        let uri = parts[0].trim().to_string();
        let kind = parts[1].trim().to_ascii_lowercase();
        let rev: u64 = parts[2]
            .trim()
            .parse()
            .map_err(|_| AssetDbError::MigrationError(format!("bad revision '{}'", parts[2])))?;
        entries.push((uri, kind, rev));
    }

    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut body = String::from("schema=v2\n");
    for (uri, kind, rev) in &entries {
        body.push_str(&format!("uri={uri};kind={kind};version={rev}\n"));
    }
    let checksum = fnv1a_64(body.as_bytes());
    body.push_str(&format!("checksum={checksum:016x}"));
    Ok(body)
}
