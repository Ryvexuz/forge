//! Unified versioned asset database (`core/asset-db`, Node 5.1).

mod cache;
pub mod catalog;
pub mod cdc;
pub mod codec;
pub mod graph;
mod lock;
mod refresh;
mod sha256;
mod store;
pub mod store_audit;
mod watcher;

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

pub use cache::{
    CacheHitStatus, DerivedCache, DerivedCacheStats, DerivedEntry, DerivedKey, DerivedPutOutcome,
    GcReport, now_unix_ms,
};
pub use codec::{
    BSDC_RKYV_LZ4_HEADER_LEN, BSDC_RKYV_LZ4_MAGIC, BSDC_RKYV_LZ4_VERSION,
    DEFAULT_MAX_DECOMPRESSED_BYTES, DerivedEntrySnapshot, DerivedIndexSnapshot,
    PackedCsrGraphSnapshot, ValidatedRkyvArchive, decode_rkyv_lz4, decode_rkyv_lz4_with_limit,
    decompress_lz4_size_prepended_guarded, encode_rkyv_lz4,
};
pub use graph::{
    EdgeAdj, EdgeDelta, EpochMark, FastMap, FastSet, FlatU32Set, MixHasher, PackedCsrGraph,
    PackedCsrOverlayBranch,
};
pub use lock::{AdvisoryFileLock, LockPolicy};
pub use sha256::{Sha256Hasher, sha256, sha256_hex, sha256_reader};
pub use store_audit::{
    AssetDbResult, AssetDiff, StoreAuditReport, StoreGcReport, gc_store_unreferenced_blobs,
    verify_store_dir,
};
pub use watcher::{
    AssetWatcher, WatchChange, WatchChangeKind, WatchChangeSet, WatchedFileState, WatcherConfig,
};

thread_local! {
    static TLS_EPOCH_MARK: RefCell<EpochMark> = RefCell::new(EpochMark::new(0));
}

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
    SoundBank,
    Animation,
    Effect,
    /// A mark on the things of a game.
    Decal,
    /// What a character does and when.
    Mind,
    /// A cutscene of a game.
    Sequence,
    /// A menu or display of a game.
    Screen,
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
            Self::SoundBank => "sound_bank",
            Self::Animation => "animation",
            Self::Effect => "effect",
            Self::Decal => "decal",
            Self::Mind => "mind",
            Self::Sequence => "sequence",
            Self::Screen => "screen",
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
            "sound_bank" | "sound-bank" | "soundbank" => Ok(Self::SoundBank),
            "animation" => Ok(Self::Animation),
            "effect" => Ok(Self::Effect),
            "decal" => Ok(Self::Decal),
            "mind" => Ok(Self::Mind),
            "sequence" => Ok(Self::Sequence),
            "screen" => Ok(Self::Screen),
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

/// A source binding pinned to the contents of one committed store snapshot.
/// Preserve this alongside the session's store reference. IDs are local to a store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetRevision {
    pub id: AssetId,
    pub uri: String,
    pub kind: AssetKind,
    pub version: u64,
    pub metadata: BTreeMap<String, String>,
    pub payload_sha256: String,
    /// SHA-256 of the manifest body, excluding its checksum trailer.
    pub manifest_sha256: String,
}

impl AssetRevision {
    /// The declared encoding, if present. Never infer it from the URI extension.
    pub fn format(&self) -> Option<&str> {
        self.metadata.get("format").map(String::as_str)
    }

    fn from_record(record: &AssetRecord, manifest_sha256: String) -> Self {
        Self {
            id: record.id,
            uri: record.uri.clone(),
            kind: record.kind,
            version: record.version,
            metadata: record.metadata.clone(),
            payload_sha256: sha256_hex(&record.payload),
            manifest_sha256,
        }
    }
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
    RevisionMismatch(AssetId),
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
    /// Not possible as asked, with the reason for the user.
    Refused(String),
}

impl fmt::Display for AssetDbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(s) => write!(f, "asset not found: {s}"),
            Self::RevisionMismatch(id) => write!(f, "store does not match pinned revision for {id:?}"),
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
            Self::Refused(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for AssetDbError {}

#[derive(Clone)]
struct Subscriber {
    name: String,
    kind_filter: Option<AssetKind>,
    queue: VecDeque<AssetEvent>,
}

#[derive(Clone)]
struct AssetSlot {
    generation: u32,
    asset_id: AssetId,
    record: Option<AssetRecord>,
    /// Forward edges: dense slot indices that this asset depends on.
    fwd: EdgeAdj,
    /// Reverse edges: dense slot indices that depend on this asset.
    rev: EdgeAdj,
    provenance: Option<ProvenanceRecord>,
}

#[derive(Clone)]
pub struct AssetDb {
    next_id: u64,
    slots: Vec<AssetSlot>,
    free_slots: Vec<u32>,
    live_count: usize,
    id_to_slot: FastMap<AssetId, (u32, u32)>,
    by_uri: FastMap<String, AssetId>,
    subscribers: Vec<Subscriber>,
}

impl Default for AssetDb {
    fn default() -> Self {
        Self::new()
    }
}

impl AssetDb {
    pub fn new() -> Self {
        Self {
            // The store requires positive asset IDs and a positive next_id even when empty.
            next_id: 1,
            slots: Vec::new(),
            free_slots: Vec::new(),
            live_count: 0,
            id_to_slot: FastMap::default(),
            by_uri: FastMap::default(),
            subscribers: Vec::new(),
        }
    }

    #[inline]
    fn slot_of(&self, id: AssetId) -> Option<u32> {
        let &(idx, generation) = self.id_to_slot.get(&id)?;
        let slot = self.slots.get(idx as usize)?;
        if slot.generation == generation && slot.record.is_some() {
            Some(idx)
        } else {
            None
        }
    }

    fn alloc_slot(&mut self, rec: AssetRecord) -> u32 {
        let id = rec.id;
        self.live_count += 1;
        if let Some(idx) = self.free_slots.pop() {
            let slot = &mut self.slots[idx as usize];
            debug_assert!(slot.record.is_none());
            slot.asset_id = id;
            slot.record = Some(rec);
            slot.fwd = EdgeAdj::default();
            slot.rev = EdgeAdj::default();
            slot.provenance = None;
            self.id_to_slot.insert(id, (idx, slot.generation));
            idx
        } else {
            let idx = u32::try_from(self.slots.len()).expect("asset slot count exceeds u32");
            let generation = 1_u32;
            self.slots.push(AssetSlot {
                generation,
                asset_id: id,
                record: Some(rec),
                fwd: EdgeAdj::default(),
                rev: EdgeAdj::default(),
                provenance: None,
            });
            self.id_to_slot.insert(id, (idx, generation));
            idx
        }
    }

    #[inline]
    fn with_epoch_mark<R>(&self, f: impl FnOnce(&mut EpochMark) -> R) -> R {
        let slot_cap = self.slots.len();
        TLS_EPOCH_MARK.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut() {
                guard.ensure_len(slot_cap);
                f(&mut guard)
            } else {
                let mut local = EpochMark::new(slot_cap as u32);
                f(&mut local)
            }
        })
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
            let slot_idx = self.slot_of(id).expect("indexed slot");
            let version = {
                let rec = self.slots[slot_idx as usize]
                    .record
                    .as_mut()
                    .expect("indexed record");
                if rec.content_hash == hash
                    && rec.kind == kind
                    && rec.metadata == metadata
                    && rec.payload == shared
                {
                    return id;
                }
                rec.kind = kind;
                rec.version += 1;
                rec.content_hash = hash;
                rec.payload = shared;
                rec.metadata = metadata;
                rec.version
            };
            self.emit_change_slot(slot_idx, id, &uri_str, kind, version, hash);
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
        let slot_idx = self.alloc_slot(rec);
        self.by_uri.insert(uri_str.clone(), id);
        self.emit_change_slot(slot_idx, id, &uri_str, kind, 1, hash);
        id
    }

    pub fn get(&self, id: AssetId) -> Option<&AssetRecord> {
        let idx = self.slot_of(id)?;
        self.slots[idx as usize].record.as_ref()
    }

    pub fn get_by_uri(&self, uri: &str) -> Option<&AssetRecord> {
        let &id = self.by_uri.get(uri)?;
        self.get(id)
    }

    pub fn set_provenance(
        &mut self,
        id: AssetId,
        provenance: ProvenanceRecord,
    ) -> Result<(), AssetDbError> {
        let Some(idx) = self.slot_of(id) else {
            return Err(AssetDbError::NotFound(format!("{id:?}")));
        };
        for parent in &provenance.parent_hashes {
            store::validate_sha256_hex(parent, "AssetDb provenance parent")?;
        }
        self.slots[idx as usize].provenance = Some(provenance);
        Ok(())
    }

    pub fn provenance(&self, id: AssetId) -> Option<&ProvenanceRecord> {
        let idx = self.slot_of(id)?;
        self.slots[idx as usize].provenance.as_ref()
    }

    /// Atomically publish selected outputs of a computation started on `base`.
    ///
    /// IDs in `outputs` belong to `worker`. The result maps those IDs and their
    /// immediate inputs to local IDs by URI. Include a new or modified input in
    /// the selection to publish it too. Other inputs must match the live data,
    /// and unrelated worker records are ignored. Changed incumbents since
    /// `base` (including lineage-only changes) invalidate the publication.
    ///
    /// Each selected record supplies its complete dependency set and optional
    /// provenance. A missing provenance record clears the prior one. When
    /// present, its parent hashes must name exactly the immediate inputs.
    /// Any change, including ancestry alone, advances the record version once.
    pub fn replace_derived_from(
        &mut self,
        base: &Self,
        worker: &Self,
        outputs: &[AssetId],
    ) -> Result<BTreeMap<AssetId, AssetId>, AssetDbError> {
        let mut selected = BTreeMap::new();
        for &id in outputs {
            let record = worker
                .get(id)
                .ok_or_else(|| AssetDbError::NotFound(format!("{id:?}")))?;
            selected.insert(id, record);
        }
        let mut ids = BTreeMap::new();
        if selected.is_empty() {
            return Ok(ids);
        }

        // Reserve IDs in worker ID order before resolving edges, including
        // references to later outputs. Stage silently until the final DAG exists.
        let mut staged = self.clone();
        for (&id, &record) in &selected {
            let local = match self.unchanged_asset(base, &record.uri)? {
                Some(existing) => existing.id,
                None => {
                    let local = AssetId(staged.next_id);
                    staged.next_id = staged.next_id.checked_add(1).ok_or_else(|| {
                        AssetDbError::CorruptStore("asset ID space exhausted".into())
                    })?;
                    staged.insert_loaded_record(AssetRecord {
                        id: local,
                        version: 1,
                        ..record.clone()
                    })?;
                    local
                }
            };
            ids.insert(id, local);
        }

        let mut changed = Vec::new();
        let mut edges = Vec::new();
        let mut hashes = BTreeMap::new();
        for (id, record) in selected {
            let local = ids[&id];
            let provenance = worker.provenance(id);
            let parents = self.derived_parent_ids(base, worker, record, &mut ids, &mut hashes)?;

            // Remove superseded edges for the whole batch before testing new
            // ones. A legitimate reversal could otherwise appear cyclic.
            let slot = staged.slot_of(local).expect("reserved output") as usize;
            if let Some(old) = self.get(local) {
                let mut replacement = AssetRecord {
                    id: local,
                    version: old.version,
                    ..record.clone()
                };
                let previous = self.dependencies(local);
                if replacement == *old
                    && previous == parents
                    && self.provenance(local) == provenance
                {
                    continue;
                }
                replacement.version = old.version.checked_add(1).ok_or_else(|| {
                    AssetDbError::CorruptStore(format!("asset version exhausted for {local:?}"))
                })?;
                staged.slots[slot].record = Some(replacement);
                for parent in previous {
                    staged.remove_dependency(local, parent);
                }
            }
            staged.slots[slot].provenance = provenance.cloned();
            edges.extend(parents.into_iter().map(|parent| (local, parent)));
            changed.push(local);
        }
        if !changed.is_empty() {
            staged.add_dependencies_batch_kahn(&edges)?;
            staged.emit_derived_changes(&mut changed)?;
            *self = staged;
        }
        Ok(ids)
    }

    fn derived_parent_ids(
        &self,
        base: &Self,
        worker: &Self,
        output: &AssetRecord,
        ids: &mut BTreeMap<AssetId, AssetId>,
        hashes: &mut BTreeMap<AssetId, String>,
    ) -> Result<Vec<AssetId>, AssetDbError> {
        let provenance = worker.provenance(output.id);
        let mut parents = Vec::new();
        let mut parent_hashes = Vec::new();
        for input in worker.dependencies(output.id) {
            let parent = worker
                .get(input)
                .ok_or_else(|| AssetDbError::NotFound(format!("{input:?}")))?;
            if provenance.is_some() {
                let hash = hashes
                    .entry(input)
                    .or_insert_with(|| sha256_hex(&parent.payload));
                parent_hashes.push(hash.clone());
            }
            if let std::collections::btree_map::Entry::Vacant(entry) = ids.entry(input) {
                let current = self
                    .unchanged_asset(base, &parent.uri)?
                    .ok_or_else(|| AssetDbError::NotFound(parent.uri.clone()))?;
                if current.kind != parent.kind
                    || current.metadata != parent.metadata
                    || current.payload != parent.payload
                {
                    return Err(AssetDbError::RevisionMismatch(current.id));
                }
                entry.insert(current.id);
            }
            parents.push(ids[&input]);
        }
        if let Some(prov) = provenance {
            let mut declared = prov.parent_hashes.clone();
            declared.sort_unstable();
            parent_hashes.sort_unstable();
            if parent_hashes != declared {
                return Err(AssetDbError::CorruptStore(format!(
                    "provenance does not match dependency hashes for '{}'",
                    output.uri
                )));
            }
        }
        parents.sort_unstable();
        Ok(parents)
    }

    fn unchanged_asset(
        &self,
        base: &Self,
        uri: &str,
    ) -> Result<Option<&AssetRecord>, AssetDbError> {
        let expected = base.get_by_uri(uri);
        let current = self.get_by_uri(uri);
        if let Some(record) = expected.or(current)
            && (expected != current
                || base.dependencies(record.id) != self.dependencies(record.id)
                || base.provenance(record.id) != self.provenance(record.id))
        {
            return Err(AssetDbError::RevisionMismatch(record.id));
        }
        Ok(current)
    }

    fn emit_derived_changes(&mut self, changed: &mut [AssetId]) -> Result<(), AssetDbError> {
        if self.subscribers.is_empty() {
            return Ok(());
        }
        // Multiple outputs can share downstream consumers. Notify each asset
        // once, in prerequisite order, with its final version and kind.
        changed.sort_unstable();
        for id in self.refresh_plan(changed)?.into_iter().flatten() {
            let record = self
                .get(id)
                .expect("refresh plan only includes live assets");
            let event = AssetEvent {
                id,
                uri: record.uri.clone(),
                kind: record.kind,
                version: record.version,
                content_hash: record.content_hash,
                is_transitive: changed.binary_search(&id).is_err(),
            };
            for subscriber in &mut self.subscribers {
                if subscriber.kind_filter.is_none_or(|kind| kind == event.kind) {
                    subscriber.queue.push_back(event.clone());
                }
            }
        }
        Ok(())
    }

    pub fn remove_by_uri(&mut self, uri: &str) -> Option<AssetRecord> {
        let id = self.by_uri.remove(uri)?;
        let slot_idx = self.slot_of(id)?;
        let rec = self.slots[slot_idx as usize].record.take()?;
        self.emit_change_slot(slot_idx, id, uri, rec.kind, rec.version, rec.content_hash);

        let targets = std::mem::take(&mut self.slots[slot_idx as usize].fwd);
        targets.for_each(|target_slot| {
            self.slots[target_slot as usize].rev.remove(slot_idx);
        });

        let dependents = std::mem::take(&mut self.slots[slot_idx as usize].rev);
        dependents.for_each(|dep_slot| {
            self.slots[dep_slot as usize].fwd.remove(slot_idx);
        });

        self.slots[slot_idx as usize].provenance = None;
        self.slots[slot_idx as usize].generation =
            self.slots[slot_idx as usize].generation.wrapping_add(1).max(1);
        self.id_to_slot.remove(&id);
        self.free_slots.push(slot_idx);
        self.live_count -= 1;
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
        let Some(dep_slot) = self.slot_of(dependent) else {
            return Err(AssetDbError::NotFound(format!("{dependent:?}")));
        };
        let Some(target_slot) = self.slot_of(depends_on) else {
            return Err(AssetDbError::NotFound(format!("{depends_on:?}")));
        };
        if dep_slot == target_slot || self.reaches_slot(target_slot, dep_slot) {
            return Err(AssetDbError::CycleDetected {
                from: dependent,
                to: depends_on,
            });
        }
        if self.slots[dep_slot as usize].fwd.insert(target_slot) {
            self.slots[target_slot as usize].rev.insert(dep_slot);
        }
        Ok(())
    }

    /// Removes a dependency edge if present; returns `true` if the edge existed.
    pub fn remove_dependency(&mut self, dependent: AssetId, depends_on: AssetId) -> bool {
        let (Some(dep_slot), Some(target_slot)) =
            (self.slot_of(dependent), self.slot_of(depends_on))
        else {
            return false;
        };
        if self.slots[dep_slot as usize].fwd.remove(target_slot) {
            self.slots[target_slot as usize].rev.remove(dep_slot);
            true
        } else {
            false
        }
    }

    pub fn transitive_dependents(&self, root: AssetId) -> Vec<AssetId> {
        self.with_epoch_mark(|scratch| self.transitive_dependents_with_scratch(root, scratch))
    }

    pub fn transitive_dependents_with_scratch(
        &self,
        root: AssetId,
        scratch: &mut EpochMark,
    ) -> Vec<AssetId> {
        let Some(root_slot) = self.slot_of(root) else {
            return Vec::new();
        };
        let slots = self.transitive_dependent_slots(root_slot, scratch);
        let mut out: Vec<AssetId> = slots
            .into_iter()
            .map(|s| self.slots[s as usize].asset_id)
            .collect();
        out.sort_unstable();
        out
    }

    fn transitive_dependent_slots(&self, root_slot: u32, scratch: &mut EpochMark) -> Vec<u32> {
        scratch.ensure_len(self.slots.len());
        scratch.reset();
        scratch.mark_if_unseen(root_slot);
        scratch.stack.push(root_slot);
        let mut out = Vec::new();
        while let Some(cur) = scratch.stack.pop() {
            self.slots[cur as usize].rev.for_each(|d| {
                if scratch.mark_if_unseen(d) {
                    out.push(d);
                    scratch.stack.push(d);
                }
            });
        }
        out
    }

    pub fn asset_count(&self) -> usize {
        self.live_count
    }

    pub fn records(&self) -> impl Iterator<Item = &AssetRecord> {
        self.slots.iter().filter_map(|s| s.record.as_ref())
    }

    pub fn dependencies(&self, id: AssetId) -> Vec<AssetId> {
        let Some(idx) = self.slot_of(id) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(self.slots[idx as usize].fwd.len());
        self.slots[idx as usize].fwd.for_each(|s| {
            out.push(self.slots[s as usize].asset_id);
        });
        out.sort_unstable();
        out
    }

    pub fn dependents(&self, id: AssetId) -> Vec<AssetId> {
        let Some(idx) = self.slot_of(id) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(self.slots[idx as usize].rev.len());
        self.slots[idx as usize].rev.for_each(|s| {
            out.push(self.slots[s as usize].asset_id);
        });
        out.sort_unstable();
        out
    }

    /// Creates an immutable CSR snapshot of the current dependency graph for read-heavy
    /// queries and counterfactual overlay branching (`PackedCsrOverlayBranch`).
    pub fn snapshot_packed_graph(&self) -> Arc<PackedCsrGraph> {
        let mut live: Vec<(AssetId, u32)> = Vec::with_capacity(self.live_count);
        for (idx, slot) in self.slots.iter().enumerate() {
            if slot.record.is_some() {
                live.push((slot.asset_id, idx as u32));
            }
        }
        live.sort_unstable_by_key(|&(id, _)| id);

        let mut slot_to_dense = vec![u32::MAX; self.slots.len()];
        let mut idx_to_id = Vec::with_capacity(live.len());
        let mut id_to_idx = FastMap::with_capacity_and_hasher(live.len(), Default::default());
        let mut edge_count = 0usize;

        for (dense_i, &(id, slot_idx)) in live.iter().enumerate() {
            let dense_u32 = dense_i as u32;
            slot_to_dense[slot_idx as usize] = dense_u32;
            idx_to_id.push(id);
            id_to_idx.insert(id, dense_u32);
            edge_count += self.slots[slot_idx as usize].fwd.len();
        }

        let mut edges = Vec::with_capacity(edge_count);
        for (dense_i, &(_, slot_idx)) in live.iter().enumerate() {
            let u_dense = dense_i as u32;
            self.slots[slot_idx as usize].fwd.for_each(|target_slot| {
                let v_dense = slot_to_dense[target_slot as usize];
                debug_assert_ne!(v_dense, u32::MAX);
                edges.push((u_dense, v_dense));
            });
        }

        PackedCsrGraph::from_sorted_ids_and_dense_edges(idx_to_id, id_to_idx, &edges)
    }

    /// Persist all records, metadata, dependency edges, and content-addressed blobs to `dir`.
    pub fn save_to_dir(&self, dir: &Path) -> Result<(), AssetDbError> {
        store::save_db_to_dir(self, dir).map(|_| ())
    }

    /// Load an `AssetDb` from `dir`, verifying manifest integrity and FNV/SHA-256 blob hashes.
    pub fn load_from_dir(dir: &Path) -> Result<Self, AssetDbError> {
        store::load_db_from_dir(dir).map(|(db, _)| db)
    }

    /// Pin a standalone source for an embedded document. Bind the same record and
    /// metadata as a single-source store. Derived assets are not portable by themselves.
    pub fn source_revision(&self, id: AssetId) -> Result<AssetRevision, AssetDbError> {
        let record = self.get(id).ok_or(AssetDbError::RevisionMismatch(id))?;
        if !self.dependencies(id).is_empty() {
            return Err(AssetDbError::RevisionMismatch(id));
        }
        Ok(AssetRevision::from_record(record, store::source_digest(record)?))
    }

    /// Validate and install one embedded source. A document load can restore an
    /// earlier version, so consumers must invalidate the previous document generation.
    /// Never retarget an alias or overwrite an unrelated record on ID collision.
    pub fn restore_source(&mut self, pin: &AssetRevision, bytes: Vec<u8>) -> Result<(), AssetDbError> {
        let id = pin.id;
        let record = AssetRecord {
            id,
            uri: pin.uri.clone(),
            kind: pin.kind,
            version: pin.version,
            content_hash: fnv1a_64(&bytes),
            payload: Arc::new(bytes),
            metadata: pin.metadata.clone(),
        };
        if AssetRevision::from_record(&record, store::source_digest(&record)?) != *pin
            || self.get_by_uri(&pin.uri).is_some_and(|rec| rec.id != id)
            || self.get(id).is_some_and(|rec| rec.uri != pin.uri || rec.kind != pin.kind)
            || !self.dependencies(id).is_empty()
        {
            return Err(AssetDbError::RevisionMismatch(id));
        }
        let hash = record.content_hash;
        let slot = if let Some(slot) = self.slot_of(id) {
            let target = &mut self.slots[slot as usize];
            target.record = Some(record);
            target.provenance = None;
            slot
        } else {
            self.next_id = self.next_id.max(id.0 + 1);
            self.by_uri.insert(pin.uri.clone(), id);
            self.alloc_slot(record)
        };
        self.emit_change_slot(slot, id, &pin.uri, pin.kind, pin.version, hash);
        Ok(())
    }

    /// Commit the database and return a pin for an existing source. An unknown ID
    /// fails before any write. Reusing the directory replaces its previous manifest.
    pub fn save_revision(&self, dir: &Path, id: AssetId) -> Result<AssetRevision, AssetDbError> {
        let record = self.get(id).ok_or_else(|| AssetDbError::NotFound(format!("{id:?}")))?;
        let digest = store::save_db_to_dir(self, dir)?;
        Ok(AssetRevision::from_record(record, digest))
    }

    /// Return a fully verified candidate for the caller to install. Reject even a
    /// valid snapshot if it differs from the expected manifest or source binding.
    pub fn load_revision(dir: &Path, expected: &AssetRevision) -> Result<Self, AssetDbError> {
        let (db, digest) = store::load_db_from_dir(dir)?;
        let record = db.get(expected.id).ok_or(AssetDbError::RevisionMismatch(expected.id))?;
        if AssetRevision::from_record(record, digest) != *expected {
            return Err(AssetDbError::RevisionMismatch(expected.id));
        }
        Ok(db)
    }

    fn reaches_slot(&self, start_slot: u32, target_slot: u32) -> bool {
        self.with_epoch_mark(|scratch| {
            scratch.reset();
            scratch.mark_if_unseen(start_slot);
            scratch.stack.push(start_slot);
            while let Some(cur) = scratch.stack.pop() {
                if cur == target_slot {
                    return true;
                }
                let mut found = false;
                self.slots[cur as usize].fwd.for_each(|n| {
                    if n == target_slot {
                        found = true;
                    } else if scratch.mark_if_unseen(n) {
                        scratch.stack.push(n);
                    }
                });
                if found {
                    return true;
                }
            }
            false
        })
    }

    fn emit_change_slot(
        &mut self,
        slot_idx: u32,
        id: AssetId,
        uri: &str,
        kind: AssetKind,
        version: u64,
        hash: u64,
    ) {
        if self.subscribers.is_empty() {
            return;
        }
        let primary = AssetEvent {
            id,
            uri: uri.to_string(),
            kind,
            version,
            content_hash: hash,
            is_transitive: false,
        };
        let mut dep_slots = self.with_epoch_mark(|scratch| {
            self.transitive_dependent_slots(slot_idx, scratch)
        });
        dep_slots.sort_unstable_by_key(|&s| self.slots[s as usize].asset_id);

        let mut dep_events = Vec::with_capacity(dep_slots.len());
        for dep_slot in dep_slots {
            if let Some(rec) = self.slots[dep_slot as usize].record.as_ref() {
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

    pub(crate) fn insert_loaded_record(&mut self, rec: AssetRecord) -> Result<(), AssetDbError> {
        if self.slot_of(rec.id).is_some() {
            return Err(AssetDbError::CorruptStore(format!(
                "duplicate asset id {}",
                rec.id.0
            )));
        }
        if self.by_uri.contains_key(&rec.uri) {
            return Err(AssetDbError::DuplicateUri(rec.uri));
        }
        self.by_uri.insert(rec.uri.clone(), rec.id);
        self.alloc_slot(rec);
        Ok(())
    }

    pub(crate) fn get_record_mut(&mut self, id: AssetId) -> Option<&mut AssetRecord> {
        let idx = self.slot_of(id)?;
        self.slots[idx as usize].record.as_mut()
    }

    pub(crate) fn insert_loaded_provenance(
        &mut self,
        id: AssetId,
        prov: ProvenanceRecord,
    ) -> Result<(), AssetDbError> {
        let Some(idx) = self.slot_of(id) else {
            return Err(AssetDbError::NotFound(format!("{id:?}")));
        };
        if self.slots[idx as usize].provenance.is_some() {
            return Err(AssetDbError::CorruptStore(format!(
                "duplicate provenance record for {id:?}"
            )));
        }
        self.slots[idx as usize].provenance = Some(prov);
        Ok(())
    }

    pub(crate) fn provenance_mut(&mut self, id: AssetId) -> Option<&mut ProvenanceRecord> {
        let idx = self.slot_of(id)?;
        self.slots[idx as usize].provenance.as_mut()
    }

    /// O(V + E) batch dependency insertion + Kahn topological cycle verification.
    pub(crate) fn add_dependencies_batch_kahn(
        &mut self,
        edges: &[(AssetId, AssetId)],
    ) -> Result<(), AssetDbError> {
        if edges.is_empty() {
            return Ok(());
        }
        for &(from_id, to_id) in edges {
            let Some(from_slot) = self.slot_of(from_id) else {
                return Err(AssetDbError::NotFound(format!("{from_id:?}")));
            };
            let Some(to_slot) = self.slot_of(to_id) else {
                return Err(AssetDbError::NotFound(format!("{to_id:?}")));
            };
            if from_slot == to_slot {
                return Err(AssetDbError::CycleDetected {
                    from: from_id,
                    to: to_id,
                });
            }
            if self.slots[from_slot as usize].fwd.insert(to_slot) {
                self.slots[to_slot as usize].rev.insert(from_slot);
            }
        }

        // Kahn topological check in O(V + E).
        let n = self.slots.len();
        let mut out_deg = vec![0_u32; n];
        let mut queue = VecDeque::new();
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.record.is_some() {
                let deg = slot.fwd.len() as u32;
                out_deg[i] = deg;
                if deg == 0 {
                    queue.push_back(i as u32);
                }
            }
        }

        let mut visited = 0_usize;
        while let Some(u) = queue.pop_front() {
            visited += 1;
            self.slots[u as usize].rev.for_each(|dep_slot| {
                let d = &mut out_deg[dep_slot as usize];
                if *d > 0 {
                    *d -= 1;
                    if *d == 0 {
                        queue.push_back(dep_slot);
                    }
                }
            });
        }

        if visited == self.live_count {
            return Ok(());
        }

        // Walk unvisited nodes along edges with out_deg > 0 to pinpoint a concrete cycle edge.
        let start = (0..n)
            .find(|&i| self.slots[i].record.is_some() && out_deg[i] > 0)
            .expect("cycle must contain at least one unvisited node") as u32;
        let mut seen = vec![false; n];
        let mut cur = start;
        loop {
            seen[cur as usize] = true;
            let mut next_opt = None;
            self.slots[cur as usize].fwd.for_each(|v| {
                if next_opt.is_none() && out_deg[v as usize] > 0 {
                    next_opt = Some(v);
                }
            });
            let next = next_opt.expect("node with out_deg > 0 must have active successor");
            if seen[next as usize] {
                return Err(AssetDbError::CycleDetected {
                    from: self.slots[cur as usize].asset_id,
                    to: self.slots[next as usize].asset_id,
                });
            }
            cur = next;
        }
    }

    pub(crate) fn sorted_live_slot_ids(&self) -> Vec<(AssetId, u32)> {
        let mut live: Vec<(AssetId, u32)> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.record.as_ref().map(|_| (s.asset_id, i as u32)))
            .collect();
        live.sort_unstable_by_key(|&(id, _)| id);
        live
    }
}

/// 64-bit FNV-1a content hash; delegates to [`foundation::hash::fnv1a64`].
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    foundation::hash::fnv1a64(bytes)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_publish_never_wraps_a_store_id_or_revision() {
        let mut target = AssetDb::new();
        let id = target.upsert("out", AssetKind::Mesh, vec![1], BTreeMap::new());
        target.get_record_mut(id).unwrap().version = u64::MAX;
        target.next_id = u64::MAX;
        let base = target.clone();
        let watch = target.subscribe("studio", None);
        // Reusing identical contents does not consume either counter.
        target.replace_derived_from(&base, &base, &[id]).unwrap();
        let mut worker = AssetDb::new();
        let changed = worker.upsert("out", AssetKind::Mesh, vec![2], BTreeMap::new());
        let new = worker.upsert("new", AssetKind::Mesh, vec![3], BTreeMap::new());
        for output in [changed, new] {
            assert!(matches!(
                target.replace_derived_from(&base, &worker, &[output]),
                Err(AssetDbError::CorruptStore(_))
            ));
            assert_eq!(target.get(id), base.get(id));
            assert_eq!(target.next_id, u64::MAX);
            assert!(target.get_by_uri("new").is_none());
            assert!(target.drain_events(watch).is_empty());
        }
    }

    /// FNV reference vectors (Noll, `test_fnv.c`); the public `fnv1a_64` must keep matching them.
    #[test]
    fn fnv1a_64_matches_published_vectors() {
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(
            fnv1a_64(&[0xff, 0x00, 0x80]),
            foundation::hash::fnv1a64(&[0xff, 0x00, 0x80])
        );
    }

    #[test]
    fn equal_fast_hash_cannot_hide_changed_bytes() {
        let mut db = AssetDb::new();
        let id = db.upsert("source", AssetKind::Texture, vec![1], BTreeMap::new());
        // Force the collision branch without relying on a particular FNV collision pair.
        db.get_record_mut(id).unwrap().content_hash = fnv1a_64(&[2]);
        let sub = db.subscribe("renderer", None);
        assert_eq!(db.upsert("source", AssetKind::Texture, vec![2], BTreeMap::new()), id);
        let updated = db.get(id).unwrap();
        assert_eq!(updated.payload.as_slice(), [2]);
        assert_eq!(updated.version, 2);
        let events = db.drain_events(sub);
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].id, events[0].version), (id, 2));
    }
}
