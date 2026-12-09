//! Deterministic filesystem `AssetWatcher` with mtime + SHA-256 verification
//! and transitive downstream invalidation across studio asset kinds.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::sha256::{sha256_hex, sha256_reader};
use crate::{AssetDb, AssetDbError, AssetEvent, AssetId, AssetKind};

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
        self.poll_inner(None)
    }

    /// Poll the watched tree, upsert created/modified assets into `db`, remove deleted assets,
    /// and emit deterministic incremental changes plus transitive downstream invalidations.
    pub fn poll(&mut self, db: &mut AssetDb) -> Result<WatchChangeSet, AssetDbError> {
        self.poll_inner(Some(db))
    }

    fn poll_inner(&mut self, mut db: Option<&mut AssetDb>) -> Result<WatchChangeSet, AssetDbError> {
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
        let mut changed_root_ids: Vec<AssetId> = Vec::new();
        let mut pre_delete_invalidations: Vec<AssetEvent> = Vec::new();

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

            match prev {
                Some(p) if p.sha256 == digest_hex && p.kind == kind => {
                    // Only mtime changed while content digest remained identical: refresh mtime, emit no event.
                    new_tracked.insert(uri, state);
                }
                Some(_) => {
                    let (asset_id, version) = if let Some(db_ref) = db.as_deref_mut() {
                        let bytes = payload_opt.unwrap_or_default();
                        let mut meta = BTreeMap::new();
                        meta.insert("sha256".to_string(), digest_hex.clone());
                        meta.insert("source_path".to_string(), normalize_slashes(&path));
                        let id = db_ref.upsert(uri.clone(), kind, bytes, meta);
                        let ver = db_ref.get(id).map_or(1, |r| r.version);
                        changed_root_ids.push(id);
                        (Some(id), ver)
                    } else {
                        (None, 0)
                    };
                    change_set.changes.push(WatchChange {
                        uri: uri.clone(),
                        path,
                        kind,
                        change: WatchChangeKind::Modified,
                        asset_id,
                        version,
                        sha256: digest_hex,
                        size_bytes: len,
                    });
                    new_tracked.insert(uri, state);
                }
                None => {
                    let (asset_id, version) = if let Some(db_ref) = db.as_deref_mut() {
                        let bytes = payload_opt.unwrap_or_default();
                        let mut meta = BTreeMap::new();
                        meta.insert("sha256".to_string(), digest_hex.clone());
                        meta.insert("source_path".to_string(), normalize_slashes(&path));
                        let id = db_ref.upsert(uri.clone(), kind, bytes, meta);
                        let ver = db_ref.get(id).map_or(1, |r| r.version);
                        changed_root_ids.push(id);
                        (Some(id), ver)
                    } else {
                        (None, 0)
                    };
                    change_set.changes.push(WatchChange {
                        uri: uri.clone(),
                        path,
                        kind,
                        change: WatchChangeKind::Created,
                        asset_id,
                        version,
                        sha256: digest_hex,
                        size_bytes: len,
                    });
                    new_tracked.insert(uri, state);
                }
            }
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
                    for dep_id in db_ref.transitive_dependents(id) {
                        if let Some(dep_rec) = db_ref.get(dep_id) {
                            pre_delete_invalidations.push(AssetEvent {
                                id: dep_rec.id,
                                uri: dep_rec.uri.clone(),
                                kind: dep_rec.kind,
                                version: dep_rec.version,
                                content_hash: dep_rec.content_hash,
                                is_transitive: true,
                            });
                        }
                    }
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

        if let Some(db_ref) = db.as_deref() {
            let mut seen_ids: BTreeSet<AssetId> = BTreeSet::new();
            for ev in pre_delete_invalidations {
                if seen_ids.insert(ev.id) {
                    change_set.transitive_invalidations.push(ev);
                }
            }
            for root_id in changed_root_ids {
                for dep_id in db_ref.transitive_dependents(root_id) {
                    if seen_ids.insert(dep_id)
                        && let Some(dep_rec) = db_ref.get(dep_id)
                    {
                        change_set.transitive_invalidations.push(AssetEvent {
                            id: dep_rec.id,
                            uri: dep_rec.uri.clone(),
                            kind: dep_rec.kind,
                            version: dep_rec.version,
                            content_hash: dep_rec.content_hash,
                            is_transitive: true,
                        });
                    }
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

fn classify_extension(ext: &str) -> AssetKind {
    match ext {
        "png" | "jpg" | "jpeg" | "exr" | "hdr" | "tga" | "bmp" | "webp" | "ktx2" | "dds" => {
            AssetKind::Texture
        }
        "obj" | "glb" | "gltf" | "fbx" | "msh" | "stl" | "ply" => AssetKind::Mesh,
        "mat" | "mtlx" | "bsmat" => AssetKind::Material,
        "step" | "stp" | "iges" | "igs" | "brep" => AssetKind::BrepPart,
        "bsscene" | "scene" | "usd" | "usda" | "usdc" | "usdz" => AssetKind::Scene,
        "lua" | "py" | "rs" | "wgsl" | "glsl" | "hlsl" => AssetKind::Script,
        "wav" | "ogg" | "flac" | "mp3" => AssetKind::Audio,
        _ => AssetKind::Generic,
    }
}
