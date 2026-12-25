//! Deterministic filesystem `AssetWatcher` with mtime + SHA-256 verification
//! and transitive downstream invalidation across studio asset kinds.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::sha256::{sha256_hex, sha256_reader};
use crate::{AssetDb, AssetDbError, AssetEvent, AssetId, AssetKind, DerivedCache};

/// Configuration for deterministic directory polling in [`AssetWatcher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatcherConfig {
    /// When true, re-verify SHA-256 even when mtime and byte length are unchanged.
    pub verify_unchanged_mtime: bool,
    /// Filename prefixes to ignore (for example `.tmp.` or `.`).
    pub ignore_prefixes: Vec<String>,
    /// Directory names to skip when walking the root tree.
    pub ignore_dirs: Vec<String>,
    /// Optional extension (lowercase, without leading `.`) overrides -> `AssetKind`.
    pub extension_overrides: BTreeMap<String, AssetKind>,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            verify_unchanged_mtime: false,
            ignore_prefixes: vec![".tmp.".to_string(), ".".to_string()],
            ignore_dirs: vec![".git".to_string(), "blobs".to_string()],
            extension_overrides: BTreeMap::new(),
        }
    }
}

/// Last observed state of a watched file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedFileState {
    pub uri: String,
    pub path: PathBuf,
    pub kind: AssetKind,
    pub mtime_nanos: u128,
    pub len: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WatchChangeKind {
    Created,
    Modified,
    Deleted,
}

impl WatchChangeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

/// Incremental change emitted for a watched source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchChange {
    pub uri: String,
    pub path: PathBuf,
    pub kind: AssetKind,
    pub change: WatchChangeKind,
    pub asset_id: Option<AssetId>,
    pub version: u64,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Result of a single deterministic poll cycle.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WatchChangeSet {
    pub changes: Vec<WatchChange>,
    pub transitive_invalidations: Vec<AssetEvent>,
    pub files_scanned: usize,
    pub hashes_computed: usize,
}

impl WatchChangeSet {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.transitive_invalidations.is_empty()
    }

    pub fn created(&self) -> impl Iterator<Item = &WatchChange> {
        self.changes
            .iter()
            .filter(|c| c.change == WatchChangeKind::Created)
    }

    pub fn modified(&self) -> impl Iterator<Item = &WatchChange> {
        self.changes
            .iter()
            .filter(|c| c.change == WatchChangeKind::Modified)
    }

    pub fn deleted(&self) -> impl Iterator<Item = &WatchChange> {
        self.changes
            .iter()
            .filter(|c| c.change == WatchChangeKind::Deleted)
    }
}

/// Deterministic directory poller combining `mtime` + file size fast-path with
/// streaming SHA-256 verification and `AssetDb` transitive downstream invalidation.
#[derive(Debug, Clone)]
pub struct AssetWatcher {
    root: PathBuf,
    uri_prefix: String,
    config: WatcherConfig,
    tracked: BTreeMap<String, WatchedFileState>,
}

impl AssetWatcher {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self::with_config(root, WatcherConfig::default())
    }

    pub fn with_config(root: impl AsRef<Path>, config: WatcherConfig) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
            uri_prefix: String::new(),
            config,
            tracked: BTreeMap::new(),
        }
    }

    pub fn set_uri_prefix(&mut self, prefix: impl Into<String>) {
        let mut p = prefix.into().replace('\\', "/");
        while p.ends_with('/') {
            p.pop();
        }
        self.uri_prefix = p;
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tracked_count(&self) -> usize {
        self.tracked.len()
    }

    pub fn state(&self, uri: &str) -> Option<&WatchedFileState> {
        self.tracked.get(uri)
    }

    /// Infer [`AssetKind`] from a file path extension using watcher overrides and defaults.
    pub fn classify_path(&self, path: &Path) -> AssetKind {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return AssetKind::Generic;
        };
        let lower = ext.to_ascii_lowercase();
        if let Some(&kind) = self.config.extension_overrides.get(&lower) {
            return kind;
        }
        classify_extension(&lower)
    }

    /// Poll the watched tree using streaming SHA-256 without inserting file payloads into an `AssetDb`.
    pub fn poll_filesystem(&mut self) -> Result<WatchChangeSet, AssetDbError> {
        self.poll_inner(None, None)
    }

    /// Poll the watched tree, upsert created/modified assets into `db`, remove deleted assets,
    /// and emit deterministic incremental changes plus transitive downstream invalidations.
    pub fn poll(&mut self, db: &mut AssetDb) -> Result<WatchChangeSet, AssetDbError> {
        self.poll_inner(Some(db), None)
    }

    /// Retire derived data when the last watched file using its source digest
    /// changes or disappears. A cache failure leaves the poll available for retry.
    pub fn poll_with_cache(
        &mut self,
        db: &mut AssetDb,
        cache: &mut DerivedCache,
    ) -> Result<WatchChangeSet, AssetDbError> {
        self.poll_inner(Some(db), Some(cache))
    }

    fn poll_inner(
        &mut self,
        mut db: Option<&mut AssetDb>,
        cache: Option<&mut DerivedCache>,
    ) -> Result<WatchChangeSet, AssetDbError> {
        if !self.root.exists() {
            return Err(AssetDbError::NotFound(format!(
                "watch root does not exist: {}",
                self.root.display()
            )));
        }

        let discovered = self.collect_files()?;
        let mut change_set = WatchChangeSet {
            files_scanned: discovered.len(),
            ..WatchChangeSet::default()
        };
        let mut new_tracked: BTreeMap<String, WatchedFileState> = BTreeMap::new();
        // Stage all fallible reads before mutating the database or notifying consumers.
        let mut pending = Vec::new();

        for (uri, path, mtime_nanos, len) in discovered {
            let kind = self.classify_path(&path);
            let prev = self.tracked.get(&uri);
            let metadata_unchanged = prev
                .is_some_and(|p| p.mtime_nanos == mtime_nanos && p.len == len && p.kind == kind);

            if metadata_unchanged && !self.config.verify_unchanged_mtime {
                if let Some(p) = prev {
                    new_tracked.insert(uri, p.clone());
                }
                continue;
            }

            change_set.hashes_computed += 1;

            let (digest_hex, payload_opt) = if db.is_some() {
                let bytes = fs::read(&path).map_err(|e| AssetDbError::Io {
                    path: path.clone(),
                    message: e.to_string(),
                })?;
                let hex = sha256_hex(&bytes);
                (hex, Some(bytes))
            } else {
                let mut file = File::open(&path).map_err(|e| AssetDbError::Io {
                    path: path.clone(),
                    message: e.to_string(),
                })?;
                let (_, hex) = sha256_reader(&mut file).map_err(|e| AssetDbError::Io {
                    path: path.clone(),
                    message: e.to_string(),
                })?;
                (hex, None)
            };

            let state = WatchedFileState {
                uri: uri.clone(),
                path: path.clone(),
                kind,
                mtime_nanos,
                len,
                sha256: digest_hex.clone(),
            };

            if !prev.is_some_and(|p| p.sha256 == digest_hex && p.kind == kind) {
                let change = WatchChange {
                    uri: uri.clone(),
                    path,
                    kind,
                    change: if prev.is_some() {
                        WatchChangeKind::Modified
                    } else {
                        WatchChangeKind::Created
                    },
                    asset_id: None,
                    version: 0,
                    sha256: digest_hex,
                    size_bytes: len,
                };
                pending.push((change, payload_opt));
            }
            new_tracked.insert(uri, state);
        }

        // Compare content across the whole poll so a rename or a shared texture
        // keeps its cached work. Evict before publishing any changes to consumers.
        if let Some(cache) = cache
            && (!pending.is_empty() || self.tracked.len() != new_tracked.len())
        {
            let mut retired: BTreeSet<_> = self.tracked.values().map(|s| &s.sha256).collect();
            for state in new_tracked.values() {
                retired.remove(&state.sha256);
            }
            for digest in retired {
                cache.invalidate_source(digest)?;
            }
        }

        let mut dependents = BTreeSet::new();
        let queue_starts: Vec<_> = db
            .iter()
            .flat_map(|db| db.subscribers.iter().map(|sub| sub.queue.len()))
            .collect();
        for (mut change, payload) in pending {
            if let (Some(db), Some(bytes)) = (db.as_deref_mut(), payload) {
                let meta = BTreeMap::from([
                    ("sha256".to_string(), change.sha256.clone()),
                    ("source_path".to_string(), normalize_slashes(&change.path)),
                ]);
                let id = db.upsert(change.uri.clone(), change.kind, bytes, meta);
                change.asset_id = Some(id);
                change.version = db.get(id).expect("just upserted").version;
                dependents.extend(db.transitive_dependents(id));
            }
            change_set.changes.push(change);
        }

        // Detect deleted files in deterministic URI order.
        for (uri, prev) in &self.tracked {
            if !new_tracked.contains_key(uri) {
                let mut deleted_id = None;
                let mut deleted_ver = 0;
                if let Some(db_ref) = db.as_deref_mut()
                    && let Some(rec) = db_ref.get_by_uri(uri)
                {
                    let id = rec.id;
                    deleted_id = Some(id);
                    deleted_ver = rec.version;
                    dependents.extend(db_ref.transitive_dependents(id));
                    let _ = db_ref.remove_by_uri(uri);
                }
                change_set.changes.push(WatchChange {
                    uri: uri.clone(),
                    path: prev.path.clone(),
                    kind: prev.kind,
                    change: WatchChangeKind::Deleted,
                    asset_id: deleted_id,
                    version: deleted_ver,
                    sha256: prev.sha256.clone(),
                    size_bytes: prev.len,
                });
            }
        }

        if let Some(db) = db {
            let primary: BTreeSet<_> = change_set
                .changes
                .iter()
                .filter_map(|c| c.asset_id)
                .collect();
            for &id in dependents.difference(&primary) {
                if let Some(rec) = db.get(id) {
                    change_set.transitive_invalidations.push(AssetEvent {
                        id,
                        uri: rec.uri.clone(),
                        kind: rec.kind,
                        version: rec.version,
                        content_hash: rec.content_hash,
                        is_transitive: true,
                    });
                }
            }

            // Only coalesce this poll's new events. Keep queued notifications from
            // earlier polls, and prefer a direct edit or deletion over invalidation.
            for (sub, start) in db.subscribers.iter_mut().zip(queue_starts) {
                if sub.queue.len() > start {
                    let mut seen = BTreeSet::new();
                    let batch = sub.queue.split_off(start);
                    sub.queue.extend(batch.into_iter().filter(|ev| {
                        !ev.is_transitive || (!primary.contains(&ev.id) && seen.insert(ev.id))
                    }));
                }
            }
        }

        change_set.changes.sort_by(|a, b| a.uri.cmp(&b.uri));
        change_set
            .transitive_invalidations
            .sort_by(|a, b| a.uri.cmp(&b.uri));
        self.tracked = new_tracked;
        Ok(change_set)
    }

    fn collect_files(&self) -> Result<Vec<(String, PathBuf, u128, u64)>, AssetDbError> {
        let mut out = Vec::new();
        self.walk_dir(&self.root, &mut out)?;
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    fn walk_dir(
        &self,
        dir: &Path,
        out: &mut Vec<(String, PathBuf, u128, u64)>,
    ) -> Result<(), AssetDbError> {
        let mut entries: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(dir).map_err(|e| AssetDbError::Io {
            path: dir.to_path_buf(),
            message: e.to_string(),
        })? {
            let entry = entry.map_err(|e| AssetDbError::Io {
                path: dir.to_path_buf(),
                message: e.to_string(),
            })?;
            entries.push(entry.path());
        }
        entries.sort();

        for path in entries {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if self
                .config
                .ignore_prefixes
                .iter()
                .any(|p| name.starts_with(p))
            {
                continue;
            }
            let meta = fs::symlink_metadata(&path).map_err(|e| AssetDbError::Io {
                path: path.clone(),
                message: e.to_string(),
            })?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if self.config.ignore_dirs.iter().any(|d| d == name) {
                    continue;
                }
                self.walk_dir(&path, out)?;
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(&self.root)
                    .map_err(|e| AssetDbError::Io {
                        path: path.clone(),
                        message: e.to_string(),
                    })?;
                let rel_norm = normalize_slashes(rel);
                let uri = if self.uri_prefix.is_empty() {
                    rel_norm
                } else {
                    format!("{}/{}", self.uri_prefix, rel_norm)
                };
                let mtime_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                out.push((uri, path, mtime_nanos, meta.len()));
            }
        }
        Ok(())
    }
}

fn normalize_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(crate) fn classify_extension(ext: &str) -> AssetKind {
    match ext {
        "png" | "jpg" | "jpeg" | "exr" | "hdr" | "tga" | "bmp" | "webp" | "ktx2" | "dds" | "tif"
        | "tiff" => {
            AssetKind::Texture
        }
        "obj" | "glb" | "gltf" | "fbx" | "msh" | "stl" | "ply" => AssetKind::Mesh,
        "mat" | "mtl" | "mtlx" | "bsmat" => AssetKind::Material,
        "step" | "stp" | "iges" | "igs" | "brep" => AssetKind::BrepPart,
        "bslevel" | "bsscene" | "scene" | "usd" | "usda" | "usdc" | "usdz" => AssetKind::Scene,
        "lua" | "luau" | "py" | "rs" | "wgsl" | "glsl" | "hlsl" => AssetKind::Script,
        "wav" | "ogg" | "flac" | "mp3" => AssetKind::Audio,
        "bsbank" => AssetKind::SoundBank,
        "bsanim" => AssetKind::Animation,
        "bsfx" => AssetKind::Effect,
        "bsdecal" => AssetKind::Decal,
        "bsmind" => AssetKind::Mind,
        "bsseq" => AssetKind::Sequence,
        "bsui" => AssetKind::Screen,
        _ => AssetKind::Generic,
    }
}
