//! Wave 3 Interactive GPU Viewport Engine (`platform/gpu` + `platform/color` + `core/asset-db`).
//!
//! Wires together:
//! - `gpu::compute_rt::GpuPathTracer` (`HardwareRayQuery` on RTX 4050 Vulkan, `ComputeBvh` fallback on DX12 WARP)
//! - `gpu::ray_query::RayQueryService` (`batch_closest_hit` click picking + dynamic `update_tlas_instances` refit)
//! - `color::ocio_lut::SharedAcesDisplayContext` (baked 65^3 OCIO ACES 2.0 `GpuLut3D` cached in `DerivedCache`)
//! - `asset_db::{AssetDb, AssetWatcher, DerivedCache, DerivedKey, ProvenanceRecord}` (live reload + persistence)

use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub mod captured_env;
pub mod user_scene;
mod wear_material;
use captured_env::CapturedEnvironment;
use user_scene::{
    MAX_USER_TRIANGLES, SourceInstance, UserMaterial, UserMaterialState, UserScene,
    build_user_atlas_and_materials,
};
pub use wear_material::add_wear_material;

use asset_db::{
    AssetDb, AssetKind, AssetRecord, AssetWatcher, DerivedCache, DerivedKey, ProvenanceRecord,
    WatchChangeKind, sha256_hex,
};
use color::ocio::WorkingSpace;
use color::ocio_lut::{LutDomain, SharedAcesDisplayContext};
use color::reference::LUT_SIZE as ACES_LUT_SIZE;
use editor_shell::viewport_state::{
    InteractiveObjectTransform, OrbitCameraState, ViewportAovMode, ViewportInspectorState,
    ViewportMaterialEdit, ViewportQualityMode,
};
use gpu::compute_rt::GpuPathTracer;
use gpu::ray_query::{RayQueryInput, RayQueryInstance, RayQueryService};
use gpu::rt_types::{
    GpuAddressMode, GpuHdriEnvMap, GpuLut3D, GpuRtMaterial, GpuRtTriangle, GpuTextureAtlas,
    GpuTextureDesc, GpuTextureFilter, GpuTextureFormat, MAT_EMISSIVE, RayTracingBackend, RtCamera,
    RtEnvironment, RtLutDomain, RtRenderOptions, RtRenderParams, RtScene, RtToneMapMode,
};

const ACES_LUT_SOURCE_TAG: &[u8] = b"OCIO_BUILTIN_V5_ACES20_SDR_REC709_V1";

/// One selectable, transformable mesh object in the interactive live viewport.
#[derive(Debug, Clone)]
pub struct LiveSceneObject {
    pub transform: InteractiveObjectTransform,
    pub mesh_id: u32,
    pub local_tris: Vec<GpuRtTriangle>,
    pub local_bounds_min: [f32; 3],
    pub local_bounds_max: [f32; 3],
}

/// Persistent `AssetWatcher` + `DerivedCache` + `AssetDb` manager for the studio viewport.
pub struct StudioAssetSync {
    pub root: PathBuf,
    pub db_dir: PathBuf,
    pub db: AssetDb,
    pub watcher: AssetWatcher,
    pub derived_cache: DerivedCache,
    /// When true, watched files are ingested into the Studio document
    /// (`workspace.context.doc.db`) and `db` keeps a persisted mirror of them.
    pub unified: bool,
    /// Outcome of the latest watched `.png` decode (S05 live sync).
    pub png_status: crate::asset_live_sync::WatchedPngStatus,
}

// A cold watcher has no stamps for deletions that happened while Studio was
// closed. Establish ownership using the ingestion record, never a URI alone.
fn watched_source(root: &Path, db: &AssetDb, rec: &AssetRecord) -> Option<PathBuf> {
    let relative = rec.uri.strip_prefix("studio://watched/")?;
    if relative.split('/').any(|part| {
        part.is_empty() || part.starts_with('.') || part == "blobs" || part.contains(['\\', ':'])
    }) {
        return None;
    }
    let source = root.join(relative);
    let provenance = db.provenance(rec.id)?;
    let digest = rec.metadata.get("sha256")?;
    if provenance.creator_tool != "desktop-studio"
        || provenance.creator_version != "wave3"
        || provenance.transform_id != "asset_watcher_ingest"
        || provenance.parent_hashes.as_slice() != std::slice::from_ref(digest)
        || provenance.params.len() != 1
        || provenance.params.get("uri") != Some(&rec.uri)
        || rec.metadata.len() != 2
        || rec.metadata.get("source_path")? != &source.to_str()?.replace('\\', "/")
    {
        return None;
    }
    Some(source)
}

/// An unavailable, removed or linked directory is never evidence that a
/// particular watched file was deleted. Require a real containing directory.
fn missing_in_watch_folder(path: &Path) -> Option<Metadata> {
    let mut parent = None;
    for dir in path
        .parent()?
        .ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let meta = dir.symlink_metadata().ok()?;
        if !meta.is_dir() || meta.is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return None;
            }
        }
        parent = Some(meta);
    }
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => parent,
        _ => None,
    }
}

fn same_watch_folder(before: &Metadata, after: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        before.dev() == after.dev() && before.ino() == after.ino()
    }
    #[cfg(not(unix))]
    {
        before
            .created()
            .is_ok_and(|stamp| after.created().ok() == Some(stamp))
    }
}

impl StudioAssetSync {
    pub fn open(watch_root: &Path, cache_root: &Path) -> Result<Self, String> {
        let db_dir = cache_root.join("asset_db");
        let manifest = db_dir.join("manifest.txt");
        let db = match std::fs::symlink_metadata(&manifest) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => AssetDb::new(),
            Err(error) => return Err(format!("inspect {}: {error}", manifest.display())),
            Ok(_) => AssetDb::load_from_dir(&db_dir)
                .map_err(|error| format!("load watched mirror {}: {error}", db_dir.display()))?,
        };
        // Keep auto-creation for a new watch. Recreating a disappeared
        // source folder would turn a missing mount into an empty scan.
        if !watch_root
            .try_exists()
            .map_err(|e| format!("inspect {}: {e}", watch_root.display()))?
        {
            if db
                .records()
                .any(|rec| watched_source(watch_root, &db, rec).is_some())
            {
                return Err(format!(
                    "watch root {} is missing, keeping its mirror",
                    watch_root.display()
                ));
            }
            std::fs::create_dir_all(watch_root)
                .map_err(|e| format!("create watch root {}: {e}", watch_root.display()))?;
        } else if !watch_root.is_dir() {
            return Err(format!(
                "watch root {} is not a directory",
                watch_root.display()
            ));
        }
        std::fs::create_dir_all(cache_root)
            .map_err(|e| format!("create cache root {}: {e}", cache_root.display()))?;
        let derived_cache = DerivedCache::open(cache_root.join("derived_cache"))
            .map_err(|e| format!("open DerivedCache failed: {e}"))?;
        let mut watcher = AssetWatcher::new(watch_root);
        watcher.set_uri_prefix("studio://watched");

        Ok(Self {
            root: watch_root.to_path_buf(),
            db_dir,
            db,
            watcher,
            derived_cache,
            unified: false,
            png_status: Default::default(),
        })
    }

    fn missing_before_initial_scan(&self) -> Vec<(String, PathBuf, Metadata)> {
        if self.watcher.tracked_count() != 0
            || !self.root.is_absolute()
            || self.watcher.root() != self.root
        {
            return Vec::new();
        }
        self.db
            .records()
            .filter_map(|rec| {
                let path = watched_source(&self.root, &self.db, rec)?;
                let folder = missing_in_watch_folder(&path)?;
                if self.watcher.classify_path(&path) != rec.kind
                    || !self.db.dependencies(rec.id).is_empty()
                    || !self.db.dependents(rec.id).is_empty()
                    || sha256_hex(&rec.payload) != rec.metadata["sha256"]
                {
                    return None;
                }
                Some((rec.uri.clone(), path, folder))
            })
            .collect()
    }

    /// Polls the watched directory for modified/created/deleted assets and updates `AssetDb` + `DerivedCache`.
    pub fn poll_changes(
        &mut self,
        inspector: &mut ViewportInspectorState,
    ) -> Result<Vec<(String, AssetKind, PathBuf)>, String> {
        self.poll_changes_into(None, inspector)
    }

    /// Like [`Self::poll_changes`], but ingests into `target` (the Studio document's
    /// `AssetDb`) when given. The persisted `db` then mirrors only the watched records,
    /// so a restart reloads the same files without persisting unrelated document assets.
    pub fn poll_changes_into(
        &mut self,
        target: Option<&mut AssetDb>,
        inspector: &mut ViewportInspectorState,
    ) -> Result<Vec<(String, AssetKind, PathBuf)>, String> {
        self.poll_for_project(target, inspector, false)
    }

    pub(crate) fn poll_for_project(
        &mut self,
        target: Option<&mut AssetDb>,
        inspector: &mut ViewportInspectorState,
        replay: bool,
    ) -> Result<Vec<(String, AssetKind, PathBuf)>, String> {
        // Poll a candidate so that even the watched file stamps and the
        // subscribers' coalesced event queues advance only after persistence.
        // AssetDb clones share immutable payloads with the live document.
        let missing = self.missing_before_initial_scan();
        let mut watcher = self.watcher.clone();
        let mut candidate = target.as_deref().unwrap_or(&self.db).clone();
        let changes = watcher
            .poll_with_cache(&mut candidate, &mut self.derived_cache)
            .map_err(|e| format!("AssetWatcher poll failed: {e}"))?;
        let mut mirror = (target.is_some() && !changes.is_empty()).then(|| self.db.clone());
        let mut reloaded = BTreeMap::new();
        for change in &changes.changes {
            if change.change == WatchChangeKind::Deleted {
                if let Some(mirror) = &mut mirror {
                    mirror.remove_by_uri(&change.uri);
                }
                continue;
            }
            let id = change
                .asset_id
                .ok_or_else(|| format!("missing watched asset {}", change.uri))?;
            let provenance = ProvenanceRecord::new(
                "desktop-studio",
                "wave3",
                "asset_watcher_ingest",
                vec![change.sha256.clone()],
                BTreeMap::from([("uri".to_string(), change.uri.clone())]),
            );
            candidate
                .set_provenance(id, provenance.clone())
                .map_err(|e| e.to_string())?;
            if let Some(mirror) = &mut mirror {
                let rec = candidate.get(id).expect("just set provenance");
                let stored = mirror.upsert(
                    &rec.uri,
                    rec.kind,
                    rec.payload.to_vec(),
                    rec.metadata.clone(),
                );
                mirror
                    .set_provenance(stored, provenance)
                    .map_err(|e| e.to_string())?;
            }
            reloaded.insert(change.uri.clone(), (change.kind, change.path.clone()));
        }

        // The filesystem poll removes an outgoing file by URI. On a project
        // switch that URI can already belong to a different record. In that
        // case rebuild the replay from the new document's untouched snapshot
        // so its edges, IDs and subscriptions stay intact.
        if replay && let Some(previous) = target.as_deref() {
            let foreign = |uri: &str| {
                let Some(current) = previous.get_by_uri(uri) else {
                    return false;
                };
                self.db.get_by_uri(uri).is_none_or(|old| {
                    old.kind != current.kind
                        || old.payload != current.payload
                        || old.metadata != current.metadata
                        || self
                            .db
                            .provenance(old.id)
                            .is_none_or(|source| previous.provenance(current.id) != Some(source))
                })
            };
            if changes.deleted().any(|change| foreign(&change.uri)) {
                candidate = previous.clone();
                for change in changes.deleted().filter(|change| !foreign(&change.uri)) {
                    candidate.remove_by_uri(&change.uri);
                }
                // Include incoming records from this poll in the replay below.
                reloaded.clear();
            }
        }

        // A project replacement can retain the same watched records while
        // losing the canvas, viewport or material that consumed them. Also
        // repair a replacement AssetDb supplied directly to poll_changes_into.
        if replay || target.is_some() {
            let source = mirror.as_ref().unwrap_or(&self.db);
            for rec in source.records() {
                let Some(state) = watcher.state(&rec.uri) else {
                    continue;
                };
                if reloaded.contains_key(&rec.uri) {
                    continue;
                }
                let provenance = source.provenance(rec.id);
                if !replay
                    && candidate.get_by_uri(&rec.uri).is_some_and(|current| {
                        current.kind == rec.kind
                            && current.content_hash == rec.content_hash
                            && current.metadata == rec.metadata
                            && candidate.provenance(current.id) == provenance
                    })
                {
                    continue;
                }
                if target.is_some() {
                    let id = candidate.upsert(
                        &rec.uri,
                        rec.kind,
                        rec.payload.to_vec(),
                        rec.metadata.clone(),
                    );
                    if let Some(source) = provenance {
                        candidate
                            .set_provenance(id, source.clone())
                            .map_err(|e| e.to_string())?;
                    }
                }
                reloaded.insert(rec.uri.clone(), (rec.kind, state.path.clone()));
            }
        }

        let mut save = !changes.is_empty();
        if !missing.is_empty() && changes.files_scanned == watcher.tracked_count() {
            let mut retired = BTreeSet::new();
            // Limit offline reconciliation to the mirror. The new target may
            // contain unrelated work, including the same URI or a reused id.
            let store = if target.is_some() {
                mirror.get_or_insert_with(|| self.db.clone())
            } else {
                &mut candidate
            };
            for (uri, path, before) in missing {
                if watcher.state(&uri).is_none()
                    && missing_in_watch_folder(&path)
                        .is_some_and(|now| same_watch_folder(&before, &now))
                    && let Some(removed) = store.remove_by_uri(&uri)
                {
                    retired.insert(removed.metadata["sha256"].clone());
                    save = true;
                }
            }
            for record in store.records() {
                if let Some(digest) = record.metadata.get("sha256") {
                    retired.remove(digest);
                }
            }
            for digest in retired {
                self.derived_cache
                    .invalidate_source(&digest)
                    .map_err(|e| format!("watch cache invalidation failed: {e}"))?;
            }
        }
        if save {
            mirror
                .as_ref()
                .unwrap_or(&candidate)
                .save_to_dir(&self.db_dir)
                .map_err(|e| {
                    format!("AssetDb save_to_dir {} failed: {e}", self.db_dir.display())
                })?;
        }
        if let Some(db) = target {
            if !changes.is_empty() || !reloaded.is_empty() {
                *db = candidate;
            }
            if let Some(mirror) = mirror {
                self.db = mirror;
            }
        } else if save {
            self.db = candidate;
        }
        self.watcher = watcher;
        inspector.watcher.enabled = true;
        inspector.watcher.watched_root = self.root.display().to_string();
        inspector.watcher.tracked_files = self.watcher.tracked_count();
        inspector.watcher.poll_count += 1;
        inspector.watcher.reload_count += reloaded.len() as u64;
        if let Some((uri, _)) = reloaded.last_key_value() {
            inspector.watcher.last_reloaded_uri.clone_from(uri);
        }
        self.sync_cache_telemetry(inspector);
        Ok(reloaded
            .into_iter()
            .map(|(uri, (kind, path))| (uri, kind, path))
            .collect())
    }

    pub fn sync_cache_telemetry(&self, inspector: &mut ViewportInspectorState) {
        let stats = self.derived_cache.stats();
        inspector.watcher.derived_cache_hits = stats.hit_count;
        inspector.watcher.derived_cache_misses = stats.miss_count;
        inspector.watcher.derived_dedup_saved_bytes = stats.dedup_saved_bytes;
        inspector.watcher.db_persisted_assets = self.db.asset_count();
    }
}

/// Bakes or retrieves the OCIO ACES 2.0 65^3 `GpuLut3D` from `DerivedCache`.
pub fn load_or_bake_aces_lut3d(
    derived_cache: Option<&mut DerivedCache>,
) -> Result<(GpuLut3D, bool), String> {
    let source_sha = sha256_hex(ACES_LUT_SOURCE_TAG);
    let params = format!("size={ACES_LUT_SIZE};domain=log2shaper(1/256,16.0);srgb=1");
    let key = DerivedKey::from_params(&source_sha, "ocio_aces2_lut3d", params.as_bytes())
        .map_err(|e| format!("DerivedKey error: {e}"))?;
    let expected_floats = (ACES_LUT_SIZE as usize).pow(3) * 4;
    let expected_bytes = expected_floats * std::mem::size_of::<f32>();

    let decode_lut = |bytes: &[u8]| -> Result<GpuLut3D, String> {
        if bytes.len() != expected_bytes {
            return Err(format!(
                "cached ACES LUT byte size mismatch: expected {expected_bytes}, got {}",
                bytes.len()
            ));
        }
        let mut entries = Vec::with_capacity(expected_floats / 4);
        let (fchunks, _) = bytes.as_chunks::<4>();
        for rgba in fchunks.as_chunks::<4>().0 {
            entries.push([
                f32::from_le_bytes(rgba[0]),
                f32::from_le_bytes(rgba[1]),
                f32::from_le_bytes(rgba[2]),
                f32::from_le_bytes(rgba[3]),
            ]);
        }
        GpuLut3D::new(
            ACES_LUT_SIZE,
            RtLutDomain::Log2Shaper {
                epsilon: 1.0 / 256.0,
                max_linear: 16.0,
            },
            true,
            entries,
        )
        .map_err(|e| format!("GpuLut3D validation failed: {e}"))
    };

    if let Some(cache) = derived_cache {
        if let Ok(Some(bytes)) = cache.get_bytes(&key)
            && let Ok(lut) = decode_lut(&bytes)
        {
            return Ok((lut, true));
        }
        let ctx = SharedAcesDisplayContext::new_srgb(
            WorkingSpace::LinearSrgb,
            ACES_LUT_SIZE,
            LutDomain::aces_hdr_default(),
        )
        .map_err(|e| format!("OCIO ACES 2.0 init failed: {e}"))?;
        let mut raw = Vec::with_capacity(expected_bytes);
        for px in ctx.baked_lut.entries_rgba_f32() {
            for c in px {
                raw.extend_from_slice(&c.to_le_bytes());
            }
        }
        let mut params = BTreeMap::new();
        params.insert("size".to_string(), ACES_LUT_SIZE.to_string());
        params.insert("view".to_string(), color::reference::VIEW.to_string());
        let prov = ProvenanceRecord {
            creator_tool: "platform/color".to_string(),
            creator_version: "2.6.0".to_string(),
            parent_hashes: vec![source_sha],
            params,
            transform_id: "ocio_aces2_lut3d".to_string(),
            timestamp_unix_ms: asset_db::now_unix_ms(),
        };
        let _ = cache.put(key, &raw, prov);
        let lut = decode_lut(&raw)?;
        return Ok((lut, false));
    }

    let ctx = SharedAcesDisplayContext::new_srgb(
        WorkingSpace::LinearSrgb,
        ACES_LUT_SIZE,
        LutDomain::aces_hdr_default(),
    )
    .map_err(|e| format!("OCIO ACES 2.0 init failed: {e}"))?;
    let lut = GpuLut3D::new(
        ACES_LUT_SIZE,
        RtLutDomain::Log2Shaper {
            epsilon: 1.0 / 256.0,
            max_linear: 16.0,
        },
        true,
        ctx.baked_lut.entries_rgba_f32().to_vec(),
    )
    .map_err(|e| format!("GpuLut3D creation failed: {e}"))?;
    Ok((lut, false))
}

/// Everything that differs between the built-in showcase and a project scene.
struct SceneState {
    rt_scene: RtScene,
    scene_objects: Vec<LiveSceneObject>,
    material_names: Vec<String>,
    base_emissions: Vec<[f32; 3]>,
    albedo_tex_id: u32,
}

/// Inspector-editable scalar fields captured at material compile time so resyncs
/// (`keep_edits = true`) and per-object material updates carry over only the fields
/// the user actually modified in the inspector.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MaterialScalars {
    base_color: [f32; 3],
    roughness: f32,
    metallic: f32,
    emission: [f32; 3],
    ior: f32,
}

impl MaterialScalars {
    fn from_rt_material(mat: &GpuRtMaterial) -> Self {
        Self {
            base_color: mat.base_color,
            roughness: mat.roughness,
            metallic: mat.metallic,
            emission: mat.emission,
            ior: mat.ior,
        }
    }

    fn apply_edits(
        self,
        current: &GpuRtMaterial,
        current_base_emission: [f32; 3],
        dst: &mut GpuRtMaterial,
        dst_base_emission: &mut [f32; 3],
    ) {
        if current.base_color != self.base_color {
            dst.base_color = current.base_color;
        }
        if current.roughness != self.roughness {
            dst.roughness = current.roughness;
        }
        if current.metallic != self.metallic {
            dst.metallic = current.metallic;
        }
        if current.emission != self.emission || current_base_emission != self.emission {
            dst.emission = current.emission;
            *dst_base_emission = if current_base_emission != self.emission {
                current_base_emission
            } else {
                current.emission
            };
        }
        if current.ior != self.ior {
            dst.ior = current.ior;
        }
    }

    fn differs_from(self, current: &GpuRtMaterial, current_base_emission: [f32; 3]) -> bool {
        current.base_color != self.base_color
            || current.roughness != self.roughness
            || current.metallic != self.metallic
            || current.emission != self.emission
            || current_base_emission != self.emission
            || current.ior != self.ior
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SceneSync {
    Current,
    Stale,
    /// The old upload is cached but its project subject has been closed.
    Detached,
}

struct SourcePlacement {
    translation: [f32; 3],
    rotation: [f32; 3],
    scale: [f32; 3],
}

/// The project scene on display, with the showcase kept for when it is closed.
struct UserSceneSlot {
    label: String,
    focus: ([f32; 3], f32),
    source_instances: Vec<SourceInstance>,
    /// Where the project places each object, before viewport edits.
    placed: Vec<SourcePlacement>,
    materials: UserMaterialState,
    /// Compiled inspector-editable scalars for each object before viewport inspector edits.
    compiled_scalars: Vec<MaterialScalars>,
    showcase: SceneState,
}

/// Unlike the picker's positional IDs, a source instance and its mesh
/// identify an object through reordering. An ambiguous key in either
/// scene cannot identify which edits to keep.
fn unique_instance_indices(
    old: &[SourceInstance],
    new: &[SourceInstance],
) -> BTreeMap<(u64, usize), Option<usize>> {
    let mut indices = BTreeMap::new();
    for (index, source) in old.iter().enumerate() {
        indices
            .entry(source.identity)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(index));
    }
    let mut seen = BTreeSet::new();
    for source in new {
        if !seen.insert(source.identity) {
            indices.remove(&source.identity);
        }
    }
    indices
}

fn same_instance_mesh(old: &LiveSceneObject, new: &LiveSceneObject) -> bool {
    // A new project can reuse both IDs and the mesh name. Compare the
    // source positions, ignoring atlas coordinates and editable materials.
    old.local_tris.len() == new.local_tris.len()
        && old
            .local_tris
            .iter()
            .zip(&new.local_tris)
            .all(|(a, b)| a.p0 == b.p0 && a.e1 == b.e1 && a.e2 == b.e2)
}

/// Interactive Wave 3 GPU Path-Tracer + Hardware Ray-Query Picker + OCIO ACES 2.0 Engine.
pub struct LiveViewportEngine {
    pub path_tracer: GpuPathTracer,
    pub ray_query: RayQueryService,
    pub rt_scene: RtScene,
    pub scene_objects: Vec<LiveSceneObject>,
    pub material_names: Vec<String>,
    pub base_emissions: Vec<[f32; 3]>,
    pub env: RtEnvironment,
    pub hdri: GpuHdriEnvMap,
    pub aces_lut: GpuLut3D,
    pub aces_lut_cache_hit: bool,
    pub last_cold_build_ms: f64,
    pub last_tlas_refit_ms: f64,
    pub last_material_upload_ms: f64,
    pub albedo_tex_id: u32,
    pub accum_rgba8: Vec<u8>,
    pub accum_w: u32,
    pub accum_h: u32,
    default_hdri: GpuHdriEnvMap,
    captured_env: Option<CapturedEnvironment>,
    last_aov: ViewportAovMode,
    last_aces_enabled: bool,
    user: Option<UserSceneSlot>,
    scene_sync: SceneSync,
}

impl LiveViewportEngine {
    pub fn new(derived_cache: Option<&mut DerivedCache>) -> Result<Self, String> {
        let t_cold0 = Instant::now();
        let gpu_ctx =
            gpu::shared_context().map_err(|e| format!("shared GpuContext init failed: {e}"))?;
        let mut path_tracer = GpuPathTracer::with_context(gpu_ctx.clone(), RayTracingBackend::Auto)
            .map_err(|e| format!("GpuPathTracer init failed: {e}"))?;
        let ray_query = RayQueryService::with_context(gpu_ctx, RayTracingBackend::Auto)
            .map_err(|e| format!("RayQueryService init failed: {e}"))?;
        let (aces_lut, aces_lut_cache_hit) = load_or_bake_aces_lut3d(derived_cache)?;
        let hdri = GpuHdriEnvMap::studio_softbox_dome(64, 32);
        path_tracer
            .set_lut3d(Some(&aces_lut))
            .map_err(|e| format!("set_lut3d failed: {e}"))?;
        path_tracer
            .set_hdri_env(Some(&hdri))
            .map_err(|e| format!("set_hdri_env failed: {e}"))?;

        let SceneState {
            rt_scene,
            scene_objects,
            material_names,
            base_emissions,
            albedo_tex_id,
        } = build_studio_showcase_scene()?;

        let env = RtEnvironment {
            enabled: false,
            sun_enabled: false,
            hdri_enabled: true,
            hdri_intensity: 0.95,
            hdri_rotation_rad: 0.35,
            ..RtEnvironment::default()
        };

        let mut engine = Self {
            path_tracer,
            ray_query,
            rt_scene,
            scene_objects,
            material_names,
            base_emissions,
            env,
            default_hdri: hdri.clone(),
            captured_env: None,
            hdri,
            aces_lut,
            aces_lut_cache_hit,
            last_cold_build_ms: 0.0,
            last_tlas_refit_ms: 0.0,
            last_material_upload_ms: 0.0,
            albedo_tex_id,
            accum_rgba8: Vec::new(),
            accum_w: 0,
            accum_h: 0,
            last_aov: ViewportAovMode::Beauty,
            last_aces_enabled: true,
            user: None,
            scene_sync: SceneSync::Current,
        };
        engine.upload_active_scene()?;
        engine.last_cold_build_ms = t_cold0.elapsed().as_secs_f64() * 1e3;
        Ok(engine)
    }

    /// Uploads `scene_objects` as new meshes to the picker and the path tracer.
    fn upload_active_scene(&mut self) -> Result<(), String> {
        let meshes: Vec<Vec<GpuRtTriangle>> = self
            .scene_objects
            .iter()
            .map(|o| o.local_tris.clone())
            .collect();
        self.ray_query
            .upload_meshes_and_instances(&meshes, &query_instances(&self.scene_objects))
            .map_err(|e| format!("RayQueryService upload failed: {e}"))?;
        rebuild_world_triangles(&self.scene_objects, &mut self.rt_scene)?;
        self.path_tracer
            .upload_scene(&mut self.rt_scene)
            .map_err(|e| format!("GpuPathTracer upload_scene failed: {e}"))
    }

    fn swap_scene(&mut self, other: &mut SceneState) {
        std::mem::swap(&mut self.rt_scene, &mut other.rt_scene);
        std::mem::swap(&mut self.scene_objects, &mut other.scene_objects);
        std::mem::swap(&mut self.material_names, &mut other.material_names);
        std::mem::swap(&mut self.base_emissions, &mut other.base_emissions);
        std::mem::swap(&mut self.albedo_tex_id, &mut other.albedo_tex_id);
    }

    /// Swaps `next` in and uploads it, leaving the replaced scene in `next`.
    /// When the upload fails, the previous scene stays active.
    fn replace_scene(&mut self, next: &mut SceneState) -> Result<(), String> {
        self.swap_scene(next);
        let uploaded = self.upload_active_scene();
        if uploaded.is_err() {
            self.swap_scene(next);
            let _ = self.upload_active_scene();
        }
        uploaded
    }

    /// Most triangles a project scene may have on this GPU.
    #[must_use]
    pub fn max_user_triangles(&self) -> usize {
        let limits = &self.path_tracer.context().limits;
        let bytes = u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size);
        let fit = bytes / std::mem::size_of::<GpuRtTriangle>() as u64;
        usize::try_from(fit)
            .unwrap_or(usize::MAX)
            .min(MAX_USER_TRIANGLES)
    }

    /// Label of the project scene on display, or `None` for the showcase.
    #[must_use]
    pub fn user_scene_label(&self) -> Option<&str> {
        self.user.as_ref().map(|user| user.label.as_str())
    }

    /// Center and radius of the project scene on display.
    #[must_use]
    pub fn user_scene_focus(&self) -> Option<([f32; 3], f32)> {
        self.user.as_ref().map(|user| user.focus)
    }

    /// The project geometry changed, so the next frame must convert it again.
    pub fn mark_user_scene_stale(&mut self) {
        if self.scene_sync != SceneSync::Detached {
            self.scene_sync = SceneSync::Stale;
        }
    }

    pub(crate) fn detach_user_scene(&mut self) {
        if self.user.is_some() {
            self.scene_sync = SceneSync::Detached;
        }
    }

    pub(crate) fn can_refresh_user_scene(&self, label: &str) -> bool {
        self.scene_sync != SceneSync::Detached && self.user_scene_label() == Some(label)
    }

    #[must_use]
    pub fn needs_user_scene(&self) -> bool {
        self.user.is_none() || self.scene_sync != SceneSync::Current
    }

    /// Displays `scene`. `keep_edits` carries the viewport's transform, live-applied
    /// material maps, and inspector scalar edits over from the previous version of the
    /// same objects. An explicit default drops material edits but keeps the transform.
    pub fn show_user_scene(&mut self, scene: UserScene, keep_edits: bool) -> Result<(), String> {
        self.show_user_scene_with_selection(scene, keep_edits, None)
            .map(|_| ())
    }

    /// Remap a selection by exactly the same identity test as the viewport
    /// edits. Publish the new ID only after both GPU uploads succeed.
    pub(crate) fn show_user_scene_with_selection(
        &mut self,
        mut scene: UserScene,
        keep_edits: bool,
        selected: Option<u64>,
    ) -> Result<Option<u64>, String> {
        let mut selection = None;
        let previous = self
            .user
            .as_ref()
            .filter(|_| keep_edits && self.can_refresh_user_scene(&scene.label));
        let mut retained = Vec::new();
        if let Some(user) = previous {
            let sources = unique_instance_indices(&user.source_instances, &scene.source_instances);
            for (index, (object, slot)) in scene
                .objects
                .iter()
                .zip(&mut scene.object_materials)
                .enumerate()
            {
                let source = scene.source_instances.get(index);
                let prior = match source {
                    Some(source) => match sources.get(&source.identity) {
                        Some(&Some(prior)) => prior,
                        _ => continue,
                    },
                    None if user.source_instances.is_empty() => index,
                    None => continue,
                };
                let Some(old) = self.scene_objects.get(prior) else {
                    continue;
                };
                let same_subject = if let Some(source) = source {
                    old.transform.object_id == user.source_instances[prior].pick_id
                        && object.transform.object_id == source.pick_id
                        && old.mesh_id as usize == prior
                        && object.mesh_id as usize == index
                        && same_instance_mesh(old, object)
                } else {
                    old.transform.object_id == object.transform.object_id
                        && old.mesh_id == object.mesh_id
                };
                if !same_subject || old.transform.name != object.transform.name {
                    continue;
                }
                if selected == Some(old.transform.object_id) {
                    selection = Some(object.transform.object_id);
                }
                let reset_material = slot.as_ref().is_some_and(UserMaterial::is_default);
                retained.push((index, prior, reset_material));
                if slot.is_none()
                    && let Some(Some(prev_mat)) = user.materials.object_materials.get(prior)
                {
                    *slot = Some(prev_mat.clone());
                }
            }
        }
        let (label, focus) = (scene.label.clone(), scene.focus());
        let source_instances = std::mem::take(&mut scene.source_instances);
        let (mut next, materials) = scene.into_state()?;
        self.check_tables_gpu_budget(&next.rt_scene.texture_atlas, &self.hdri)?;
        let compiled_scalars: Vec<MaterialScalars> = next
            .rt_scene
            .materials
            .iter()
            .map(MaterialScalars::from_rt_material)
            .collect();
        let placed: Vec<_> = next
            .scene_objects
            .iter()
            .map(|o| SourcePlacement {
                translation: o.transform.translation,
                rotation: o.transform.rotation_euler,
                scale: o.transform.scale,
            })
            .collect();
        if let Some(user) = previous {
            for (index, prior, reset_material) in retained {
                let object = &mut next.scene_objects[index];
                let old = &self.scene_objects[prior];
                let Some(was) = user.placed.get(prior) else {
                    continue;
                };
                for k in 0..3 {
                    object.transform.translation[k] +=
                        old.transform.translation[k] - was.translation[k];
                    if old.transform.rotation_euler[k] != was.rotation[k] {
                        object.transform.rotation_euler[k] = old.transform.rotation_euler[k];
                    }
                    if old.transform.scale[k] != was.scale[k] {
                        object.transform.scale[k] = old.transform.scale[k];
                    }
                }
                // Keep only scalar fields the user actually edited in the inspector so new
                // material values and texture multipliers are not overwritten.
                if !reset_material
                    && old.transform.material_id as usize == prior
                    && let (Some(edited), Some(&baseline)) = (
                        self.rt_scene.materials.get(prior),
                        user.compiled_scalars.get(prior),
                    )
                {
                    let old_base_em = self
                        .base_emissions
                        .get(prior)
                        .copied()
                        .unwrap_or(edited.emission);
                    baseline.apply_edits(
                        edited,
                        old_base_em,
                        &mut next.rt_scene.materials[index],
                        &mut next.base_emissions[index],
                    );
                }
            }
        }
        self.replace_scene(&mut next)?;
        let showcase = self.user.take().map_or(next, |user| user.showcase);
        self.user = Some(UserSceneSlot {
            label,
            focus,
            source_instances,
            placed,
            materials,
            compiled_scalars,
            showcase,
        });
        self.scene_sync = SceneSync::Current;
        Ok(selection)
    }

    pub(crate) fn has_user_material(&self) -> bool {
        self.user
            .as_ref()
            .is_some_and(|user| user.materials.object_materials.iter().any(Option::is_some))
    }

    /// Returns the active captured EXR environment, if one is loaded.
    #[must_use]
    pub fn captured_env(&self) -> Option<&CapturedEnvironment> {
        self.captured_env.as_ref()
    }

    /// Returns `true` when a captured EXR environment overrides the default studio dome.
    #[must_use]
    pub fn has_captured_env(&self) -> bool {
        self.captured_env.is_some()
    }

    /// Installs a decoded [`CapturedEnvironment`] on the live path tracer.
    ///
    /// Checks the GPU storage buffer budget before uploading; on error the previous
    /// environment stays active.
    pub fn set_captured_env(&mut self, captured: CapturedEnvironment) -> Result<(), String> {
        self.check_tables_gpu_budget(&self.rt_scene.texture_atlas, &captured.hdri)?;
        self.path_tracer
            .set_hdri_env(Some(&captured.hdri))
            .map_err(|e| format!("set_captured_env failed: {e}"))?;
        self.hdri = captured.hdri.clone();
        self.captured_env = Some(captured);
        Ok(())
    }

    /// Decodes an OpenEXR environment from bytes and installs it on the live path tracer.
    pub fn load_captured_env_from_bytes(
        &mut self,
        label: impl Into<String>,
        bytes: &[u8],
    ) -> Result<(), String> {
        let captured = CapturedEnvironment::from_exr_bytes(label, bytes)?;
        self.set_captured_env(captured)
    }

    /// Reads and decodes an OpenEXR environment from `path` and installs it on the live path tracer.
    pub fn load_captured_env_from_path(&mut self, path: &Path) -> Result<(), String> {
        let captured = CapturedEnvironment::from_exr_file(path)?;
        self.set_captured_env(captured)
    }

    /// Clears any captured EXR environment and restores the default studio softbox dome.
    /// Returns `false` when the default environment was already active.
    pub fn clear_captured_env(&mut self) -> Result<bool, String> {
        if self.captured_env.is_none() {
            return Ok(false);
        }
        self.path_tracer
            .set_hdri_env(Some(&self.default_hdri))
            .map_err(|e| format!("clear_captured_env failed: {e}"))?;
        self.hdri = self.default_hdri.clone();
        self.captured_env = None;
        Ok(true)
    }

    /// Applies `material` (normal, roughness, metallic, coat, and/or albedo maps) to the
    /// active project scene. Pass `object_id = None` to apply to every user object, or
    /// `Some(id)` to target one object.
    pub fn set_user_material(
        &mut self,
        object_id: Option<u64>,
        material: UserMaterial,
    ) -> Result<(), String> {
        material.validate()?;
        let stored = (!material.is_default()).then_some(material);
        self.apply_user_material_change(object_id, stored)?;
        Ok(())
    }

    /// Restores the default W17-C vertex-color material on the targeted user object(s).
    /// Returns `false` when neither a custom material nor inspector edits were present.
    pub fn clear_user_material(&mut self, object_id: Option<u64>) -> Result<bool, String> {
        self.apply_user_material_change(object_id, None)
    }

    /// Returns the active [`UserMaterial`] attached to user object `object_id`, if any.
    #[must_use]
    pub fn user_material(&self, object_id: u64) -> Option<&UserMaterial> {
        let user = self.user.as_ref()?;
        let index = self
            .scene_objects
            .iter()
            .position(|o| o.transform.object_id == object_id)?;
        user.materials
            .object_materials
            .get(index)
            .and_then(Option::as_ref)
    }

    fn apply_user_material_change(
        &mut self,
        object_id: Option<u64>,
        material: Option<UserMaterial>,
    ) -> Result<bool, String> {
        if self.user.is_none() {
            return Err("No project scene is active in the live viewport".into());
        }
        let target_indices: Vec<usize> = match object_id {
            Some(id) => {
                let idx = self
                    .scene_objects
                    .iter()
                    .position(|o| o.transform.object_id == id)
                    .ok_or_else(|| format!("User scene object #{id} not found"))?;
                vec![idx]
            }
            None => (0..self.scene_objects.len()).collect(),
        };

        let mut user = self.user.take().expect("checked above");
        let prev_materials = user.materials.object_materials.clone();
        let prev_surface_flags = user.materials.surface_uv_active.clone();

        let mut changed = false;
        for &idx in &target_indices {
            let slot_changed = user
                .materials
                .object_materials
                .get_mut(idx)
                .is_some_and(|slot| {
                    if *slot != material {
                        *slot = material.clone();
                        true
                    } else {
                        false
                    }
                });
            let edits_to_reset = user.compiled_scalars.get(idx).is_some_and(|&baseline| {
                self.rt_scene.materials.get(idx).is_some_and(|cur| {
                    let base_em = self
                        .base_emissions
                        .get(idx)
                        .copied()
                        .unwrap_or(cur.emission);
                    baseline.differs_from(cur, base_em)
                })
            });
            if slot_changed || edits_to_reset {
                changed = true;
            }
        }
        if !changed {
            self.user = Some(user);
            return Ok(false);
        }

        let mut staged_objects = self.scene_objects.clone();
        let built = build_user_atlas_and_materials(&mut staged_objects, &mut user.materials);
        let (new_atlas, new_palette_id, mut new_materials, uvs_changed) = match built {
            Ok(res) => res,
            Err(err) => {
                user.materials.object_materials = prev_materials;
                user.materials.surface_uv_active = prev_surface_flags;
                self.user = Some(user);
                return Err(err);
            }
        };

        if let Err(err) = self.check_tables_gpu_budget(&new_atlas, &self.hdri) {
            user.materials.object_materials = prev_materials;
            user.materials.surface_uv_active = prev_surface_flags;
            self.user = Some(user);
            return Err(err);
        }

        let new_compiled_scalars: Vec<MaterialScalars> = new_materials
            .iter()
            .map(MaterialScalars::from_rt_material)
            .collect();
        let mut new_base_emissions: Vec<[f32; 3]> =
            new_materials.iter().map(|m| m.emission).collect();

        // Preserve inspector scalar edits on objects that were not targeted by this change.
        for idx in 0..new_materials.len() {
            if target_indices.contains(&idx) {
                continue;
            }
            if let (Some(cur), Some(&baseline)) = (
                self.rt_scene.materials.get(idx),
                user.compiled_scalars.get(idx),
            ) {
                let cur_base_em = self
                    .base_emissions
                    .get(idx)
                    .copied()
                    .unwrap_or(cur.emission);
                baseline.apply_edits(
                    cur,
                    cur_base_em,
                    &mut new_materials[idx],
                    &mut new_base_emissions[idx],
                );
            }
        }

        let prev_objects = std::mem::replace(&mut self.scene_objects, staged_objects);
        let prev_atlas = std::mem::replace(&mut self.rt_scene.texture_atlas, new_atlas);
        let prev_rt_materials = std::mem::replace(&mut self.rt_scene.materials, new_materials);
        let prev_albedo_id = std::mem::replace(&mut self.albedo_tex_id, new_palette_id);
        let prev_emissions = std::mem::replace(&mut self.base_emissions, new_base_emissions);
        let prev_compiled_scalars =
            std::mem::replace(&mut user.compiled_scalars, new_compiled_scalars);

        let upload_res = (|| -> Result<(), String> {
            if uvs_changed {
                rebuild_world_triangles(&self.scene_objects, &mut self.rt_scene)?;
            }
            self.path_tracer
                .upload_scene(&mut self.rt_scene)
                .map_err(|e| format!("upload_scene after material map update failed: {e}"))
        })();

        if let Err(err) = upload_res {
            self.scene_objects = prev_objects;
            self.rt_scene.texture_atlas = prev_atlas;
            self.rt_scene.materials = prev_rt_materials;
            self.albedo_tex_id = prev_albedo_id;
            self.base_emissions = prev_emissions;
            user.materials.object_materials = prev_materials;
            user.materials.surface_uv_active = prev_surface_flags;
            user.compiled_scalars = prev_compiled_scalars;
            if uvs_changed {
                let _ = rebuild_world_triangles(&self.scene_objects, &mut self.rt_scene);
            }
            let _ = self.path_tracer.upload_scene(&mut self.rt_scene);
            self.user = Some(user);
            return Err(err);
        }

        self.user = Some(user);
        Ok(true)
    }

    fn check_tables_gpu_budget(
        &self,
        atlas: &GpuTextureAtlas,
        hdri: &GpuHdriEnvMap,
    ) -> Result<(), String> {
        let limits = &self.path_tracer.context().limits;
        let max_bytes =
            u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size);
        let lut_bytes = (self.aces_lut.entries.len() as u64).saturating_mul(16);
        let atlas_bytes = atlas_gpu_bytes(atlas);
        let hdri_bytes = hdri_gpu_bytes(hdri);
        let total = lut_bytes
            .saturating_add(atlas_bytes)
            .saturating_add(hdri_bytes);
        if total > max_bytes {
            return Err(format!(
                "Environment and material maps require {total} bytes, exceeding GPU storage buffer limit {max_bytes} bytes"
            ));
        }
        Ok(())
    }

    /// Returns to the showcase with its earlier edits. `false` when it was already shown.
    pub fn show_showcase(&mut self) -> Result<bool, String> {
        let Some(mut user) = self.user.take() else {
            return Ok(false);
        };
        if let Err(e) = self.replace_scene(&mut user.showcase) {
            self.user = Some(user);
            return Err(e);
        }
        self.scene_sync = SceneSync::Current;
        Ok(true)
    }

    #[must_use]
    pub fn active_rt_backend(&self) -> RayTracingBackend {
        self.path_tracer.active_rt_backend()
    }

    #[must_use]
    pub fn active_rt_backend_label(&self) -> &'static str {
        match self.path_tracer.active_rt_backend() {
            RayTracingBackend::HardwareRayQuery => "HW-RayQuery",
            RayTracingBackend::ComputeBvh => {
                if self.path_tracer.is_software_fallback() {
                    "ComputeBvh (software-emulation)"
                } else {
                    "ComputeBvh"
                }
            }
            RayTracingBackend::Auto => "Auto",
        }
    }

    #[must_use]
    pub fn find_object(&self, object_id: u64) -> Option<&LiveSceneObject> {
        self.scene_objects
            .iter()
            .find(|o| o.transform.object_id == object_id)
    }

    #[must_use]
    pub fn find_object_mut(&mut self, object_id: u64) -> Option<&mut LiveSceneObject> {
        self.scene_objects
            .iter_mut()
            .find(|o| o.transform.object_id == object_id)
    }

    /// The object selected when nothing else is: the project's first, or GoldSphere.
    #[must_use]
    pub fn default_object_id(&self) -> Option<u64> {
        let index = usize::from(self.user.is_none());
        self.scene_objects.get(index).map(|o| o.transform.object_id)
    }

    /// Ray-picks an object in the viewport using shared `RayQueryService::batch_closest_hit`.
    pub fn pick_object_at_norm(
        &mut self,
        camera: &OrbitCameraState,
        aspect: f32,
        norm_x: f32,
        norm_y: f32,
    ) -> Result<(Option<u64>, f64), String> {
        let rt_cam = orbit_to_rt_camera(camera);
        let ray_dir = viewport_ray_dir_rt(&rt_cam, aspect, norm_x, norm_y);
        let ray = RayQueryInput {
            origin: rt_cam.origin,
            t_min: 1e-4,
            dir: ray_dir,
            t_max: 1e6,
        };
        let t0 = Instant::now();
        let batch = self
            .ray_query
            .batch_closest_hit(&[ray])
            .map_err(|e| format!("RayQueryService pick failed: {e}"))?;
        let pick_ms = t0.elapsed().as_secs_f64() * 1e3;
        let hit = batch.results.first().copied();
        let picked = hit.and_then(|h| {
            if h.hit != 0 {
                self.scene_objects
                    .get(h.instance_index as usize)
                    .map(|o| o.transform.object_id)
            } else {
                None
            }
        });
        Ok((picked, pick_ms))
    }

    /// Incrementally updates `RayQueryService` TLAS instances (zero BLAS rebuild) and syncs
    /// transformed triangles to `GpuPathTracer` without regenerating source meshes.
    pub fn sync_object_transforms(&mut self) -> Result<(f64, f64), String> {
        let instances = query_instances(&self.scene_objects);
        let tlas_ms = self
            .ray_query
            .update_tlas_instances(&instances)
            .map_err(|e| format!("update_tlas_instances failed: {e}"))?;
        self.last_tlas_refit_ms = tlas_ms;

        let t_up0 = Instant::now();
        rebuild_world_triangles(&self.scene_objects, &mut self.rt_scene)?;
        self.path_tracer
            .upload_scene(&mut self.rt_scene)
            .map_err(|e| format!("upload_scene after transform failed: {e}"))?;
        let total_update_ms = tlas_ms + t_up0.elapsed().as_secs_f64() * 1e3;
        Ok((tlas_ms, total_update_ms))
    }

    /// Updates materials and area light emissions in place without rebuilding BVH or meshes.
    pub fn sync_materials_and_lighting(&mut self, light_intensity: f32) -> Result<f64, String> {
        let t0 = Instant::now();
        apply_light_scale(&mut self.rt_scene, &self.base_emissions, light_intensity);
        // `rt_scene.bvh_dirty` stays false so `ensure_bvh_built` is skipped!
        self.path_tracer
            .upload_scene(&mut self.rt_scene)
            .map_err(|e| format!("upload_scene material update failed: {e}"))?;
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        self.last_material_upload_ms = ms;
        Ok(ms)
    }

    /// Replaces the showcase floor's albedo texture and re-uploads to GPU. While a project
    /// scene is displayed, the texture waits with the showcase: that scene has its own colors.
    pub fn reload_albedo_texture_rgba8(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        let mut atlas = GpuTextureAtlas::new();
        let tex_id = atlas
            .add_rgba8(
                GpuTextureDesc {
                    width,
                    height,
                    format: GpuTextureFormat::Rgba8Srgb,
                    filter: GpuTextureFilter::Trilinear,
                    address_u: GpuAddressMode::Repeat,
                    address_v: GpuAddressMode::Repeat,
                    generate_mipmaps: true,
                },
                rgba,
            )
            .map_err(|e| format!("reload_albedo_texture_rgba8 failed: {e}"))?;
        if let Some(user) = &mut self.user {
            user.showcase.rt_scene.texture_atlas = atlas;
            user.showcase.albedo_tex_id = tex_id;
            if let Some(floor_mat) = user.showcase.rt_scene.materials.get_mut(0) {
                floor_mat.albedo_tex = tex_id;
            }
            return Ok(());
        }
        self.rt_scene.texture_atlas = atlas;
        self.albedo_tex_id = tex_id;
        if let Some(floor_mat) = self.rt_scene.materials.get_mut(0) {
            floor_mat.albedo_tex = tex_id;
        }
        self.path_tracer
            .upload_scene(&mut self.rt_scene)
            .map_err(|e| format!("upload_scene after texture reload failed: {e}"))?;
        Ok(())
    }

    /// Syncs `ViewportInspectorState` selection fields from the active object/material.
    pub fn refresh_inspector_selection(&self, inspector: &mut ViewportInspectorState) {
        let Some(sel_id) = inspector.selected_object_id else {
            inspector.selected_transform = None;
            inspector.selected_material = None;
            return;
        };
        let Some(obj) = self.find_object(sel_id) else {
            inspector.selected_transform = None;
            inspector.selected_material = None;
            return;
        };
        inspector.selected_transform = Some(obj.transform.clone());
        let mid = obj.transform.material_id as usize;
        if let Some(mat) = self.rt_scene.materials.get(mid) {
            let name = self
                .material_names
                .get(mid)
                .cloned()
                .unwrap_or_else(|| format!("Material {mid}"));
            inspector.selected_material = Some(ViewportMaterialEdit {
                material_id: obj.transform.material_id,
                name,
                base_color: mat.base_color,
                roughness: mat.roughness,
                metallic: mat.metallic,
                emission: mat.emission,
                ior: mat.ior,
            });
        }
    }

    /// A click and the next traced frame must see the same transforms.
    pub(crate) fn sync_pending_transforms(
        &mut self,
        inspector: &mut ViewportInspectorState,
    ) -> Result<(), String> {
        if inspector.scene_tlas_dirty {
            let (tlas_ms, _) = self.sync_object_transforms()?;
            inspector.accum.last_tlas_update_ms = tlas_ms;
            inspector.scene_tlas_dirty = false;
        }
        Ok(())
    }

    /// Applies any dirty transform/material/lighting edits and renders the next progressive
    /// or interactive GPU frame into `self.accum_rgba8`, returning `(w, h, rgba8)`.
    pub fn render_step(
        &mut self,
        inspector: &mut ViewportInspectorState,
        target_w: u32,
        target_h: u32,
    ) -> Result<(u32, u32, &[u8]), String> {
        let target_w = target_w.max(1);
        let target_h = target_h.max(1);

        self.sync_pending_transforms(inspector)?;
        if inspector.material_dirty {
            let mat_ms = self.sync_materials_and_lighting(inspector.lighting.light_intensity)?;
            inspector.accum.last_material_update_ms = mat_ms;
            inspector.material_dirty = false;
        }

        self.env.hdri_intensity = inspector.lighting.hdri_intensity;
        self.env.hdri_rotation_rad = inspector.lighting.hdri_rotation_rad;

        if inspector.aov_mode != self.last_aov
            || inspector.lighting.aces_ocio_enabled != self.last_aces_enabled
        {
            inspector.accum_dirty = true;
            inspector.accum.accumulated_spp = 0;
            inspector.accum.converged = false;
            self.last_aov = inspector.aov_mode;
            self.last_aces_enabled = inspector.lighting.aces_ocio_enabled;
        }

        let low_res_nav =
            inspector.accum.is_navigating || inspector.quality_mode == ViewportQualityMode::Preview;
        let div = if low_res_nav {
            inspector.accum.interactive_scale_div.max(1)
        } else {
            1
        };
        let render_w = (target_w / div).max(64);
        let render_h = (target_h / div).max(64);

        let size_changed = self.accum_w != render_w || self.accum_h != render_h;
        let need_reset = inspector.accum_dirty || size_changed || low_res_nav;

        if !need_reset
            && inspector.accum.converged
            && self.accum_rgba8.len() == (render_w * render_h * 4) as usize
        {
            inspector.accum.active_rt_backend = self.active_rt_backend_label().to_string();
            return Ok((self.accum_w, self.accum_h, &self.accum_rgba8));
        }

        let sample_offset = if need_reset {
            0
        } else {
            inspector.accum.accumulated_spp
        };
        let want_aovs = inspector.aov_mode != ViewportAovMode::Beauty;
        let tone_map = if inspector.lighting.aces_ocio_enabled {
            RtToneMapMode::Lut3D
        } else {
            RtToneMapMode::AcesFilmic
        };

        let rt_cam = orbit_to_rt_camera(&inspector.camera);
        let options = RtRenderOptions {
            params: RtRenderParams {
                width: render_w,
                height: render_h,
                samples_per_dispatch: 1,
                sample_offset,
                max_bounces: if low_res_nav { 3 } else { 5 },
                base_seed: 2026,
                reset_accum: need_reset,
                exposure_scale: 1.0,
                tone_map,
                readback_hdr: false,
            },
            exposure_ev: inspector.lighting.exposure_ev,
            white_balance_temp_k: inspector.lighting.white_balance_k,
            white_balance_tint: 0.0,
            output_aovs: want_aovs,
            readback_display: true,
        };

        let out = self
            .path_tracer
            .render_with_options(&rt_cam, &self.env, &options)
            .map_err(|e| format!("GpuPathTracer render failed: {e}"))?;

        self.accum_w = render_w;
        self.accum_h = render_h;
        self.accum_rgba8 = match inspector.aov_mode {
            ViewportAovMode::Beauty => out.display_rgba8,
            ViewportAovMode::Albedo => {
                if let Some(ref alb) = out.albedo_aov {
                    linear_aov_to_rgba8(alb, false)
                } else {
                    out.display_rgba8
                }
            }
            ViewportAovMode::Normal => {
                if let Some(ref norm) = out.normal_aov {
                    linear_aov_to_rgba8(norm, true)
                } else {
                    out.display_rgba8
                }
            }
        };

        inspector.accum_dirty = false;
        inspector.accum.accumulated_spp = out.total_samples;
        inspector.accum.converged = !low_res_nav && out.total_samples >= inspector.accum.target_spp;
        inspector.accum.is_navigating = false;
        inspector.accum.last_render_width = render_w;
        inspector.accum.last_render_height = render_h;
        inspector.accum.last_pass_ms = out.wall_ms;
        inspector.accum.last_mrays_per_sec = out.mrays_per_sec;
        inspector.accum.active_rt_backend = self.active_rt_backend_label().to_string();

        Ok((self.accum_w, self.accum_h, &self.accum_rgba8))
    }

    /// Renders a multi-spp benchmark pass at explicit dimensions (`width x height`).
    #[allow(clippy::too_many_arguments)]
    pub fn render_benchmark_pass(
        &mut self,
        camera: &OrbitCameraState,
        width: u32,
        height: u32,
        spp: u32,
        reset_accum: bool,
        sample_offset: u32,
        aces_lut: bool,
    ) -> Result<gpu::rt_types::RtRenderOutput, String> {
        let rt_cam = orbit_to_rt_camera(camera);
        let options = RtRenderOptions {
            params: RtRenderParams {
                width,
                height,
                samples_per_dispatch: spp.max(1),
                sample_offset,
                max_bounces: 4,
                base_seed: 2026,
                reset_accum,
                exposure_scale: 1.0,
                tone_map: if aces_lut {
                    RtToneMapMode::Lut3D
                } else {
                    RtToneMapMode::AcesFilmic
                },
                readback_hdr: false,
            },
            exposure_ev: 0.0,
            white_balance_temp_k: 6500.0,
            white_balance_tint: 0.0,
            output_aovs: false,
            readback_display: true,
        };
        self.path_tracer
            .render_with_options(&rt_cam, &self.env, &options)
            .map_err(|e| format!("benchmark render failed: {e}"))
    }
}

/// Converts an `OrbitCameraState` into `gpu::rt_types::RtCamera`.
#[must_use]
pub fn orbit_to_rt_camera(cam: &OrbitCameraState) -> RtCamera {
    let (eye, forward, right, up) = cam.basis();
    RtCamera {
        origin: eye,
        forward,
        right,
        up,
        fov_y_rad: cam.fov_y_rad,
        aperture_radius: cam.aperture_radius,
        focus_distance: cam.focus_distance,
    }
}

fn viewport_ray_dir_rt(cam: &RtCamera, aspect: f32, norm_x: f32, norm_y: f32) -> [f32; 3] {
    let tan_half_v = (cam.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
    let tan_half_h = tan_half_v * aspect.max(0.01);
    let ndc_x = norm_x * 2.0 - 1.0;
    let ndc_y = 1.0 - norm_y * 2.0;
    normalize3([
        cam.forward[0] + cam.right[0] * (ndc_x * tan_half_h) + cam.up[0] * (ndc_y * tan_half_v),
        cam.forward[1] + cam.right[1] * (ndc_x * tan_half_h) + cam.up[1] * (ndc_y * tan_half_v),
        cam.forward[2] + cam.right[2] * (ndc_x * tan_half_h) + cam.up[2] * (ndc_y * tan_half_v),
    ])
}

/// Parses an ASCII (`P3`) or binary (`P6`) PPM image into `(width, height, rgba8)` for live reload.
/// Accepts one raster with maxval 1..=255 within the standard media decode bounds.
pub fn decode_ppm_rgba8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut i = 0usize;
    let mut tokens = Vec::new();
    let skip_ws_comments = |idx: &mut usize| {
        while *idx < bytes.len() {
            if bytes[*idx].is_ascii_whitespace() {
                *idx += 1;
            } else if bytes[*idx] == b'#' {
                while *idx < bytes.len() && bytes[*idx] != b'\n' {
                    *idx += 1;
                }
            } else {
                break;
            }
        }
    };
    while tokens.len() < 4 && i < bytes.len() {
        skip_ws_comments(&mut i);
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'#' {
            i += 1;
        }
        tokens.push(std::str::from_utf8(&bytes[start..i]).map_err(|e| e.to_string())?);
    }
    if tokens.len() < 4 {
        return Err("PPM header truncated".to_string());
    }
    let magic = tokens[0];
    let w: u32 = tokens[1].parse().map_err(|_| "invalid PPM width")?;
    let h: u32 = tokens[2].parse().map_err(|_| "invalid PPM height")?;
    let max_val: u32 = tokens[3].parse().map_err(|_| "invalid PPM maxval")?;
    if w == 0 || h == 0 || max_val == 0 || max_val > 255 {
        return Err("unsupported PPM dimensions or maxval".to_string());
    }
    let len = mediaio::limits::DecodeLimits::standard_4k().check_dimensions(w, h, 4)?;
    let scale = |v: u32| -> Result<u8, String> {
        if v > max_val {
            return Err("PPM sample exceeds maxval".into());
        }
        Ok(((v * 255 + max_val / 2) / max_val) as u8)
    };
    let mut out = Vec::new();
    if magic == "P6" {
        // Consume only the separator. A pixel component can itself be whitespace or '#'.
        if !bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            return Err("missing P6 PPM raster separator".into());
        }
        let raster_len = len / 4 * 3;
        i += if bytes[i..].starts_with(b"\r\n") && bytes.len() - i == raster_len + 2 {
            2
        } else {
            1
        };
        let data = &bytes[i..];
        if data.len() != raster_len {
            return Err("expected exactly one P6 PPM raster".into());
        }
        out.reserve_exact(len);
        for &[r, g, b] in data.as_chunks::<3>().0 {
            out.extend_from_slice(&[scale(r.into())?, scale(g.into())?, scale(b.into())?, 255]);
        }
    } else if magic == "P3" {
        let mut samples = std::str::from_utf8(&bytes[i..])
            .map_err(|e| e.to_string())?
            .lines()
            .flat_map(|line| line.split('#').next().unwrap().split_ascii_whitespace());
        let mut next = || {
            let value = samples
                .next()
                .ok_or("P3 PPM pixel payload truncated")?
                .parse::<u32>()
                .map_err(|_| "invalid P3 PPM sample")?;
            scale(value)
        };
        for _ in 0..len / 4 {
            out.extend_from_slice(&[next()?, next()?, next()?, 255]);
        }
        if samples.next().is_some() {
            return Err("expected exactly one P3 PPM raster".into());
        }
    } else {
        return Err(format!("unsupported PPM magic '{magic}'"));
    }
    Ok((w, h, out))
}

fn linear_aov_to_rgba8(buf: &[[f32; 4]], is_normal: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len() * 4);
    for px in buf {
        if is_normal {
            let r = ((px[0] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            let g = ((px[1] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            let b = ((px[2] * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            out.extend_from_slice(&[r, g, b, 255]);
        } else {
            let r = (linear_to_srgb_ch(px[0].clamp(0.0, 1.0)) * 255.0).round() as u8;
            let g = (linear_to_srgb_ch(px[1].clamp(0.0, 1.0)) * 255.0).round() as u8;
            let b = (linear_to_srgb_ch(px[2].clamp(0.0, 1.0)) * 255.0).round() as u8;
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
    out
}

fn linear_to_srgb_ch(c: f32) -> f32 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn atlas_gpu_bytes(atlas: &GpuTextureAtlas) -> u64 {
    let mut vec4s = 0_u64;
    for id in 0..atlas.len() as u32 {
        vec4s = vec4s.saturating_add(6);
        if let Some(desc) = atlas.desc(id) {
            let mut w = u64::from(desc.width);
            let mut h = u64::from(desc.height);
            vec4s = vec4s.saturating_add(w.saturating_mul(h));
            if desc.generate_mipmaps {
                let mut mips = 1_u32;
                while (w > 1 || h > 1) && mips < 16 {
                    w = (w / 2).max(1);
                    h = (h / 2).max(1);
                    vec4s = vec4s.saturating_add(w.saturating_mul(h));
                    mips += 1;
                }
            }
        }
    }
    vec4s.saturating_mul(16)
}

fn hdri_gpu_bytes(hdri: &GpuHdriEnvMap) -> u64 {
    let pixels = hdri.pixels.len() as u64;
    let marginal = (hdri.marginal_cdf.len() as u64).div_ceil(4);
    let conditional = (hdri.conditional_cdf.len() as u64).div_ceil(4);
    let meta = 6_u64;
    (pixels + marginal + conditional + meta).saturating_mul(16)
}

fn query_instances(objects: &[LiveSceneObject]) -> Vec<RayQueryInstance> {
    objects
        .iter()
        .enumerate()
        .map(|(idx, obj)| RayQueryInstance {
            mesh_id: obj.mesh_id,
            transform: obj.transform.to_row_major_3x4(),
            custom_index: idx as u32,
            mask: 0xFF,
        })
        .collect()
}

fn build_studio_showcase_scene() -> Result<SceneState, String> {
    let mut scene = RtScene::new();

    // Procedural checker albedo texture (128x128 RGBA8 sRGB)
    let tex_w = 64_u32;
    let tex_h = 64_u32;
    let mut checker = Vec::with_capacity((tex_w * tex_h * 4) as usize);
    for y in 0..tex_h {
        for x in 0..tex_w {
            let tile = ((x / 8) + (y / 8)) % 2 == 0;
            if tile {
                checker.extend_from_slice(&[205, 210, 218, 255]);
            } else {
                checker.extend_from_slice(&[110, 118, 132, 255]);
            }
        }
    }
    let checker_tex = scene
        .add_texture_rgba8(
            GpuTextureDesc {
                width: tex_w,
                height: tex_h,
                format: GpuTextureFormat::Rgba8Srgb,
                filter: GpuTextureFilter::Trilinear,
                address_u: GpuAddressMode::Repeat,
                address_v: GpuAddressMode::Repeat,
                generate_mipmaps: true,
            },
            &checker,
        )
        .map_err(|e| format!("add checker texture failed: {e}"))?;

    let mut floor_mat = GpuRtMaterial::diffuse([0.82, 0.84, 0.88]).with_albedo_tex(checker_tex);
    floor_mat.uv_scale = [6.0, 6.0];
    floor_mat.roughness = 0.85;

    let gold_mat = GpuRtMaterial::metallic_roughness([0.96, 0.77, 0.35], 1.0, 0.16);
    let glass_mat = GpuRtMaterial::dielectric([0.96, 0.99, 1.0], 1.5);
    let skin_mat = GpuRtMaterial::skin([0.82, 0.61, 0.50], 0.38, 0.55, [1.0, 0.38, 0.22]);
    let cloth_mat =
        GpuRtMaterial::cloth([0.22, 0.38, 0.68], 0.62, [0.85, 0.90, 1.0], 0.32, 0.25, 0.0);
    let pedestal_mat = GpuRtMaterial::metallic_roughness([0.26, 0.29, 0.34], 0.12, 0.42);
    let light_mat = GpuRtMaterial::emissive([18.0, 16.5, 14.2]);

    let m_floor = scene.add_material(floor_mat);
    let m_gold = scene.add_material(gold_mat);
    let m_glass = scene.add_material(glass_mat);
    let m_skin = scene.add_material(skin_mat);
    let m_cloth = scene.add_material(cloth_mat);
    let m_pedestal = scene.add_material(pedestal_mat);
    let m_light = scene.add_material(light_mat);

    let material_names = vec![
        "CheckerFloor".to_string(),
        "BrushedGold".to_string(),
        "ClearGlass".to_string(),
        "SculptSkin".to_string(),
        "WovenCloth".to_string(),
        "SlatePedestal".to_string(),
        "StudioSoftbox".to_string(),
    ];
    let base_emissions: Vec<[f32; 3]> = scene.materials.iter().map(|m| m.emission).collect();

    let scene_objects = vec![
        make_quad_object(
            1,
            "StudioFloor",
            0,
            m_floor,
            [
                [-4.5, 0.0, 4.5],
                [4.5, 0.0, 4.5],
                [4.5, 0.0, -4.5],
                [-4.5, 0.0, -4.5],
            ],
        ),
        make_sphere_object(
            2,
            "GoldSphere",
            1,
            m_gold,
            [-0.95, 0.95, -0.15],
            0.48,
            (16, 24),
        ),
        make_sphere_object(
            3,
            "GlassSphere",
            2,
            m_glass,
            [0.95, 0.52, 0.35],
            0.50,
            (16, 24),
        ),
        make_sphere_object(4, "SkinBust", 3, m_skin, [0.0, 1.05, -0.55], 0.45, (16, 24)),
        make_box_object(
            5,
            "ClothBanner",
            4,
            m_cloth,
            [0.0, 0.85, -1.35],
            [1.15, 0.72, 0.08],
        ),
        make_box_object(
            6,
            "Pedestal",
            5,
            m_pedestal,
            [-0.95, 0.24, -0.15],
            [0.44, 0.24, 0.44],
        ),
        make_quad_object(
            7,
            "KeySoftbox",
            6,
            m_light,
            [
                [-0.9, 3.2, -0.9],
                [0.9, 3.2, -0.9],
                [0.9, 3.2, 0.9],
                [-0.9, 3.2, 0.9],
            ],
        ),
    ];

    Ok(SceneState {
        rt_scene: scene,
        scene_objects,
        material_names,
        base_emissions,
        albedo_tex_id: checker_tex,
    })
}

fn make_quad_object(
    id: u64,
    name: &str,
    mesh_id: u32,
    material_id: u32,
    quad: [[f32; 3]; 4],
) -> LiveSceneObject {
    let mut tmp = RtScene::new();
    tmp.add_quad(quad[0], quad[1], quad[2], quad[3], material_id);
    build_live_object(
        id,
        name,
        mesh_id,
        material_id,
        [0.0, 0.0, 0.0],
        tmp.triangles,
    )
}

fn make_box_object(
    id: u64,
    name: &str,
    mesh_id: u32,
    material_id: u32,
    center: [f32; 3],
    half: [f32; 3],
) -> LiveSceneObject {
    let mut tmp = RtScene::new();
    tmp.add_box(
        [-half[0], -half[1], -half[2]],
        [half[0], half[1], half[2]],
        material_id,
    );
    build_live_object(id, name, mesh_id, material_id, center, tmp.triangles)
}

fn make_sphere_object(
    id: u64,
    name: &str,
    mesh_id: u32,
    material_id: u32,
    center: [f32; 3],
    radius: f32,
    stacks_slices: (u32, u32),
) -> LiveSceneObject {
    let mut tmp = RtScene::new();
    tmp.add_uv_sphere(
        [0.0, 0.0, 0.0],
        radius,
        stacks_slices.0,
        stacks_slices.1,
        material_id,
    );
    build_live_object(id, name, mesh_id, material_id, center, tmp.triangles)
}

fn build_live_object(
    id: u64,
    name: &str,
    mesh_id: u32,
    material_id: u32,
    translation: [f32; 3],
    local_tris: Vec<GpuRtTriangle>,
) -> LiveSceneObject {
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    for t in &local_tris {
        for p in user_scene::triangle_corners(t) {
            for k in 0..3 {
                bmin[k] = bmin[k].min(p[k]);
                bmax[k] = bmax[k].max(p[k]);
            }
        }
    }
    let mut tr = InteractiveObjectTransform::new(id, name, material_id);
    tr.translation = translation;
    LiveSceneObject {
        transform: tr,
        mesh_id,
        local_tris,
        local_bounds_min: bmin,
        local_bounds_max: bmax,
    }
}

fn apply_light_scale(scene: &mut RtScene, base_emissions: &[[f32; 3]], light_intensity: f32) {
    let scale = light_intensity.clamp(0.0, 20.0);
    for (mat_idx, mat) in scene.materials.iter_mut().enumerate() {
        if mat.material_type == MAT_EMISSIVE
            && let Some(base) = base_emissions.get(mat_idx)
        {
            mat.emission = [base[0] * scale, base[1] * scale, base[2] * scale];
        }
    }
    for light in &mut scene.lights {
        let mat_id = scene
            .triangles
            .get(light.tri_index as usize)
            .map(|t| t.material_id as usize);
        if let Some(mid) = mat_id
            && let Some(mat) = scene.materials.get(mid)
        {
            light.emission = mat.emission;
        }
    }
}

/// Reproduce the next live beauty frame without mutating the editor or consuming its dirty flags.
pub(super) fn freeze_scene(
    scene: &RtScene,
    objects: &[LiveSceneObject],
    base_emissions: &[[f32; 3]],
    inspector: &ViewportInspectorState,
) -> Result<RtScene, String> {
    let mut frozen = scene.clone();
    if inspector.scene_tlas_dirty {
        rebuild_world_triangles(objects, &mut frozen)?;
    }
    if inspector.material_dirty {
        apply_light_scale(
            &mut frozen,
            base_emissions,
            inspector.lighting.light_intensity,
        );
    }
    Ok(frozen)
}

fn rebuild_world_triangles(
    objects: &[LiveSceneObject],
    rt_scene: &mut RtScene,
) -> Result<(), String> {
    rt_scene.clear_direct_triangles();
    for obj in objects {
        let m = obj.transform.to_row_major_3x4();
        let mat_id = obj.transform.material_id;
        for tri in &obj.local_tris {
            let p0 = xform_point(m, tri.p0);
            let p1 = xform_point(m, add3(tri.p0, tri.e1));
            let p2 = xform_point(m, add3(tri.p0, tri.e2));
            let n0 = xform_vec_norm(m, tri.n0);
            let n1 = xform_vec_norm(m, tri.n1);
            let n2 = xform_vec_norm(m, tri.n2);
            let t0 = xform_vec_norm(m, tri.t0);
            let t1 = xform_vec_norm(m, tri.t1);
            let t2 = xform_vec_norm(m, tri.t2);
            // The builder also invalidates area-light geometry and triangle IDs on a refit.
            rt_scene.add_triangle_full(
                p0,
                p1,
                p2,
                n0,
                n1,
                n2,
                t0,
                t1,
                t2,
                tri.tangent_sign,
                tri.uv0,
                tri.uv1,
                tri.uv2,
                tri.flags,
                mat_id,
            );
        }
    }
    rt_scene
        .build_bvh()
        .map_err(|e| format!("rebuild_world_triangles build_bvh failed: {e}"))
}

#[inline]
fn xform_point(m: [f32; 12], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3],
        m[4] * p[0] + m[5] * p[1] + m[6] * p[2] + m[7],
        m[8] * p[0] + m[9] * p[1] + m[10] * p[2] + m[11],
    ]
}

#[inline]
fn xform_vec_norm(m: [f32; 12], v: [f32; 3]) -> [f32; 3] {
    normalize3([
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[4] * v[0] + m[5] * v[1] + m[6] * v[2],
        m[8] * v[0] + m[9] * v[1] + m[10] * v[2],
    ])
}

#[inline]
fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    (foundation::vec::Vec3::from_array(a) + foundation::vec::Vec3::from_array(b)).to_array()
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    foundation::vec::Vec3::from_array(v)
        .try_normalize_scaled()
        .unwrap_or(foundation::vec::Vec3::new(0.0, 1.0, 0.0))
        .to_array()
}
#[test]
fn rebuilding_an_expanded_scene_replaces_only_the_direct_geometry() {
    let mut scene = RtScene::new();
    scene.add_material(GpuRtMaterial::default());
    scene.add_triangle([0., 0., 0.], [1., 0., 0.], [0., 1., 0.], 0);
    let proto = scene.add_prototype(&[scene.triangles[0]]);
    let mut instance = gpu::rt_types::RtInstance::identity(proto);
    instance.transform[3] = 8.;
    scene.add_instance(instance);
    scene.build_bvh().unwrap();

    let objects = [make_quad_object(
        1,
        "replacement",
        0,
        0,
        [[2., 0., 0.], [3., 0., 0.], [3., 1., 0.], [2., 1., 0.]],
    )];
    for _ in 0..2 {
        rebuild_world_triangles(&objects, &mut scene).unwrap();
        assert_eq!(scene.direct_triangles().len(), 2);
        assert!(scene.direct_triangles().iter().all(|t| t.p0[0] >= 2.));
        assert_eq!(scene.triangles.len(), 3);
        assert!(scene.triangles.iter().any(|t| t.p0 == [8., 0., 0.]));
    }
}

#[test]
fn background_snapshot_applies_pending_transform_and_light_without_touching_editor() {
    let mut live = build_studio_showcase_scene().unwrap();
    rebuild_world_triangles(&live.scene_objects, &mut live.rt_scene).unwrap();
    let count = live.rt_scene.triangles.len();
    let floor = live.scene_objects[0].transform.material_id;
    let floor_min = |s: &RtScene| {
        s.triangles
            .iter()
            .filter(|t| t.material_id == floor)
            .map(|t| t.p0[0])
            .reduce(f32::min)
            .unwrap()
    };
    let before = floor_min(&live.rt_scene);
    live.scene_objects[0].transform.translation[0] += 2.25;
    live.scene_objects.last_mut().unwrap().transform.translation[1] += 1.25;
    live.rt_scene.materials[1].roughness = 0.27;
    let mut inspector = ViewportInspectorState::default();
    inspector.mark_scene_transform_changed();
    inspector.mark_material_or_lighting_changed();
    inspector.lighting.light_intensity = 0.5;
    let scene = freeze_scene(
        &live.rt_scene,
        &live.scene_objects,
        &live.base_emissions,
        &inspector,
    )
    .unwrap();
    assert!(inspector.scene_tlas_dirty && inspector.material_dirty);
    assert_eq!(floor_min(&live.rt_scene), before);
    assert_eq!(floor_min(&scene), before + 2.25);
    assert_eq!(scene.triangles.len(), count);
    live.rt_scene.materials[1].roughness = 0.95;
    live.rt_scene.texture_atlas = GpuTextureAtlas::new();
    assert_eq!(scene.materials[1].roughness, 0.27);
    let sample = scene
        .texture_atlas
        .sample_rgba(live.albedo_tex_id, [0.04, 0.04], 0.);
    assert!((sample[0] - 0.6105).abs() < 0.002, "checker {sample:?}");
    let expected = live.base_emissions.last().unwrap().map(|v| v * 0.5);
    assert_eq!(scene.lights.len(), 2);
    for (id, light) in scene.lights.iter().enumerate() {
        assert!(
            (light.p0[1] - 4.45).abs() < 1e-5,
            "stale area light {:?}",
            light.p0
        );
        let tri = scene.triangles[light.tri_index as usize];
        assert_eq!(tri.light_id, id as u32);
        assert_eq!(light.p0, tri.p0);
        assert_eq!(light.emission, expected);
    }
}
