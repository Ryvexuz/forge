//! S05 unified AssetDB live sync (Node 5.1, progress idea #16).
//!
//! `--assets <dir>` (or an auto-detected `./.broadsword-assets`) watches a folder
//! and ingests every file into the Studio document (`workspace.context.doc.db`), the
//! same store the Image Studio canvas, the DCC preview and the Game Preview read.
//! A watched `.png` is decoded through `DerivedCache` (warm across restarts), pushed
//! into the live path-traced DCC viewport and, for the hero texture
//! (`painted_albedo.png`), committed as a new revision of
//! `textures://hero/painted_albedo.png` so both DCC and Game Preview redraw.
//! A PNG that fails to decode is recorded and the last good render is kept.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use asset_db::{AssetDbError, CacheHitStatus, DerivedKey, ProvenanceRecord, sha256_hex};
use mediaio::{limits::DecodeLimits, png::decode_png_raw};

use crate::DesktopStudioApp;
use crate::live_viewport::StudioAssetSync;
use crate::studio_shell::{ImageDocument, interactive::TexturePaintCanvas};

/// Folder auto-watched when Studio starts in a directory that contains it.
pub const AUTO_ASSETS_DIR: &str = ".broadsword-assets";
/// Cache folder inside the watched root. Dot-prefixed, so the watcher skips it.
pub const CACHE_DIR: &str = ".cache";
/// Watched file name routed to the shared hero albedo (`textures://hero/painted_albedo.png`).
pub const HERO_PNG_NAME: &str = "painted_albedo.png";
/// `DerivedCache` transform for decoded watched PNGs.
pub const PNG_DECODE_TRANSFORM: &str = "desktop-studio/png_rgba8_decode";
const PNG_DECODE_PARAMS: &[u8] = b"v1;rgba8;srgb;straight;top-left";
const HERO_URI: &str = "textures://hero/painted_albedo.png";
const MAX_PNG_SIDE: u32 = 8192;

/// Result of applying one watched PNG revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedPngReport {
    pub uri: String,
    pub sha256: String,
    pub width: u32,
    pub height: u32,
    pub cache: CacheHitStatus,
    /// New `textures://hero/painted_albedo.png` version when the file is the hero texture.
    pub hero_version: Option<u64>,
    /// True when the live DCC path-traced viewport received the full-resolution texture.
    pub viewport_reloaded: bool,
}

/// Running S05 live-sync telemetry kept on [`StudioAssetSync`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchedPngStatus {
    pub last_applied: Option<WatchedPngReport>,
    /// Most recent rejected PNG (`uri`, reason). The previous render stays on screen.
    pub last_rejected: Option<(String, String)>,
    pub applied: u64,
    pub rejected: u64,
}

/// Decodes any PNG colour type / bit depth to straight RGBA8 within fixed limits.
pub fn decode_png_rgba8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let limits = DecodeLimits {
        max_width: MAX_PNG_SIDE,
        max_height: MAX_PNG_SIDE,
        max_pixels: u64::from(MAX_PNG_SIDE) * u64::from(MAX_PNG_SIDE),
        ..DecodeLimits::standard_4k()
    };
    let raw = decode_png_raw(bytes, &limits).map_err(|e| e.to_string())?;
    let rgba16 = raw.to_rgba16().map_err(|e| e.to_string())?;
    // `to_rgba16` widens 8-bit samples as `v * 257`; the high byte is exact.
    let rgba = rgba16.iter().map(|v| (v >> 8) as u8).collect();
    Ok((raw.width, raw.height, rgba))
}

fn pack(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + rgba.len());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(rgba);
    out
}

fn unpack(bytes: &[u8]) -> Result<(u32, u32, &[u8]), String> {
    let (head, rgba) = bytes
        .split_first_chunk::<8>()
        .ok_or("cached PNG decode is truncated")?;
    let width = u32::from_le_bytes(head[..4].try_into().expect("4 bytes"));
    let height = u32::from_le_bytes(head[4..].try_into().expect("4 bytes"));
    if width == 0 || height == 0 || rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
        return Err("cached PNG decode has the wrong size".into());
    }
    Ok((width, height, rgba))
}

/// `DerivedCache` key for a watched PNG's decoded pixels.
pub fn png_decode_key(source_sha256: &str) -> Result<DerivedKey, String> {
    DerivedKey::from_params(source_sha256, PNG_DECODE_TRANSFORM, PNG_DECODE_PARAMS)
        .map_err(|e| e.to_string())
}

/// True when a watched URI names the shared hero albedo.
pub fn is_hero_png(uri: &str) -> bool {
    uri.rsplit('/').next() == Some(HERO_PNG_NAME)
}

/// Resolves the folder to watch: an explicit `--assets` path, else `<cwd>/.broadsword-assets`
/// when that directory exists. Returns `None` when neither applies. A symlinked auto folder
/// is still returned (not followed) so [`DesktopStudioApp::attach_assets_dir_in`] refuses it
/// loudly instead of silently skipping it.
pub fn resolve_assets_dir(explicit: Option<&Path>, cwd: &Path) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return Some(dir.to_path_buf());
    }
    let auto = cwd.join(AUTO_ASSETS_DIR);
    std::fs::symlink_metadata(&auto)
        .is_ok_and(|m| m.is_dir() || m.file_type().is_symlink())
        .then_some(auto)
}

/// Refuses a watch or cache root that is, or holds, a symlink where Studio would write or
/// walk. Matches `AssetWatcher`'s no-symlink walk: nothing outside the real folder is read
/// or written. Paths that do not exist yet are allowed (they are created as real folders).
pub fn reject_symlinked_roots(watch_root: &Path, cache_root: &Path) -> Result<(), String> {
    let paths = [
        watch_root.to_path_buf(),
        cache_root.to_path_buf(),
        cache_root.join("asset_db"),
        cache_root.join("derived_cache"),
    ];
    for path in &paths {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "refusing symlinked asset folder {}",
                    path.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(format!("{} is not a directory", path.display()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Ok(())
}

/// Box-filters (in linear light, via [`ImageDocument`]) an RGBA8 image to the 64×64 hero canvas.
fn hero_pixels(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<[u8; 4]>, String> {
    let mut source = TexturePaintCanvas::default();
    source.width = width as usize;
    source.height = height as usize;
    source.pixels = rgba.as_chunks::<4>().0.to_vec();
    let doc = ImageDocument::from_habit_canvas(&source).map_err(|e| e.to_string())?;
    let mut hero = TexturePaintCanvas::default();
    doc.sync_to_habit_canvas(&mut hero)
        .map_err(|e| e.to_string())?;
    Ok(hero.pixels)
}

impl DesktopStudioApp {
    /// Watches `watch_root` and ingests into the Studio document `AssetDb` (single source
    /// of truth for Image Studio, DCC and Game Preview). `cache_root` holds the persisted
    /// mirror and the `DerivedCache`. Existing files are applied immediately.
    pub fn enable_unified_asset_sync(
        &mut self,
        watch_root: &Path,
        cache_root: &Path,
    ) -> Result<usize, String> {
        reject_symlinked_roots(watch_root, cache_root)?;
        let mut sync = StudioAssetSync::open(watch_root, cache_root)?;
        sync.unified = true;
        self.asset_sync = Some(sync);
        self.poll_asset_watcher()
    }

    /// Startup hook for `--assets <dir>` / auto `.broadsword-assets`. Returns the watched folder.
    pub fn attach_assets_dir(
        &mut self,
        explicit: Option<&Path>,
    ) -> Result<Option<PathBuf>, String> {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        self.attach_assets_dir_in(explicit, &cwd)
    }

    /// [`Self::attach_assets_dir`] with an explicit working directory. A symlinked assets
    /// folder (explicit or auto) or `.cache` is refused before anything is created or written.
    pub fn attach_assets_dir_in(
        &mut self,
        explicit: Option<&Path>,
        cwd: &Path,
    ) -> Result<Option<PathBuf>, String> {
        let Some(dir) = resolve_assets_dir(explicit, cwd) else {
            return Ok(None);
        };
        let meta = std::fs::symlink_metadata(&dir)
            .map_err(|e| format!("--assets {}: {e}", dir.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "--assets {} is a symlink; refusing to follow it",
                dir.display()
            ));
        }
        if !meta.is_dir() {
            return Err(format!("--assets {} is not a directory", dir.display()));
        }
        let applied = self.enable_unified_asset_sync(&dir, &dir.join(CACHE_DIR))?;
        self.mode_status = format!("Watching {} ({applied} assets applied)", dir.display());
        Ok(Some(dir))
    }

    /// Latest S05 PNG sync telemetry, when a watcher is attached.
    pub fn watched_png_status(&self) -> Option<&WatchedPngStatus> {
        self.asset_sync.as_ref().map(|s| &s.png_status)
    }

    /// Decodes a watched PNG (through `DerivedCache`) and pushes it to the live DCC viewport
    /// and, for the hero texture, to the shared document source read by DCC and Game Preview.
    /// A decode failure keeps the previous render and returns `Ok(false)`.
    pub(crate) fn apply_watched_png(&mut self, uri: &str, path: &Path) -> Result<bool, String> {
        let Some(sync) = self.asset_sync.as_mut() else {
            return Ok(false);
        };
        let store = if sync.unified {
            &self.workspace.context.doc.db
        } else {
            &sync.db
        };
        // Use the exact bytes the watcher ingested, not a second racy read.
        let bytes = match store.get_by_uri(uri) {
            Some(record) => record.payload.to_vec(),
            None => std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?,
        };
        let sha = sha256_hex(&bytes);
        let key = png_decode_key(&sha)?;
        let provenance = ProvenanceRecord::new(
            "desktop-studio",
            "s05",
            PNG_DECODE_TRANSFORM,
            vec![sha.clone()],
            BTreeMap::from([("uri".to_string(), uri.to_string())]),
        );
        let decoded = sync.derived_cache.get_or_compute(key, provenance, || {
            decode_png_rgba8(&bytes)
                .map(|(w, h, rgba)| pack(w, h, &rgba))
                .map_err(AssetDbError::CorruptStore)
        });
        let (packed, cache) = match decoded {
            Ok(ok) => ok,
            Err(err) => {
                let reason = match err {
                    AssetDbError::CorruptStore(m) => m,
                    other => other.to_string(),
                };
                sync.png_status.rejected += 1;
                sync.png_status.last_rejected = Some((uri.to_string(), reason.clone()));
                self.mode_status = format!("Kept last good texture. {uri}: {reason}");
                return Ok(false);
            }
        };
        let (width, height, rgba) = unpack(&packed)?;

        let mut viewport_reloaded = false;
        if let Some(engine) = self.live_viewport.as_mut() {
            engine.reload_albedo_texture_rgba8(width, height, rgba)?;
            self.viewport_inspector.reset_accumulation();
            viewport_reloaded = true;
        }

        let mut hero_version = None;
        if is_hero_png(uri) {
            let pixels = hero_pixels(width, height, rgba)?;
            let db = &self.workspace.context.doc.db;
            let unchanged = self.workspace.interactive.paint.pixels == pixels
                && db
                    .get_by_uri(HERO_URI)
                    .is_some_and(|r| r.payload.as_slice() == pixels.as_flattened());
            // A background file edit never switches the user's view; it only
            // records an undoable canvas revision and republishes the source.
            if !unchanged {
                let paint = &mut self.workspace.interactive.paint;
                paint.begin_stroke();
                paint.pixels = pixels;
                let version = paint.commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                self.workspace.context.selected_uri = Some(HERO_URI.to_string());
                self.refresh_active_hero();
                hero_version = Some(version);
            }
        }

        let report = WatchedPngReport {
            uri: uri.to_string(),
            sha256: sha,
            width,
            height,
            cache,
            hero_version,
            viewport_reloaded,
        };
        self.mode_status = format!(
            "reloaded png {uri} {width}x{height}{}",
            hero_version.map_or(String::new(), |v| format!(" -> hero v{v}"))
        );
        if let Some(sync) = self.asset_sync.as_mut() {
            sync.png_status.applied += 1;
            sync.png_status.last_applied = Some(report);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_round_trips_rgba8_and_rejects_garbage() {
        let rgba: Vec<u8> = (0..4 * 3 * 2).map(|i| (i * 11) as u8).collect();
        let png = mediaio::export_rgba_png_bytes(3, 2, &rgba).unwrap();
        assert_eq!(decode_png_rgba8(&png).unwrap(), (3, 2, rgba.clone()));
        let packed = pack(3, 2, &rgba);
        assert_eq!(unpack(&packed).unwrap(), (3, 2, rgba.as_slice()));
        assert!(unpack(&packed[..10]).is_err());
        let mut broken = png.clone();
        broken.truncate(png.len() / 2);
        assert!(decode_png_rgba8(&broken).is_err());
        assert!(decode_png_rgba8(b"not a png").is_err());
    }

    #[test]
    fn hero_routing_and_assets_dir_resolution() {
        assert!(is_hero_png(
            "studio://watched/textures/hero/painted_albedo.png"
        ));
        assert!(is_hero_png("studio://watched/painted_albedo.png"));
        assert!(!is_hero_png("studio://watched/painted_albedo.png.bak"));
        assert!(!is_hero_png("studio://watched/floor.png"));
        let base = std::env::temp_dir().join(format!("bs-s05-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        assert_eq!(resolve_assets_dir(None, &base), None);
        std::fs::create_dir_all(base.join(AUTO_ASSETS_DIR)).unwrap();
        assert_eq!(
            resolve_assets_dir(None, &base),
            Some(base.join(AUTO_ASSETS_DIR))
        );
        let explicit = base.join("explicit");
        assert_eq!(
            resolve_assets_dir(Some(&explicit), &base),
            Some(explicit.clone())
        );
        #[cfg(unix)]
        {
            let linked = base.join("linked");
            std::fs::create_dir_all(linked.join("target")).unwrap();
            std::os::unix::fs::symlink(linked.join("target"), linked.join(AUTO_ASSETS_DIR))
                .unwrap();
            // Returned unfollowed so the caller can refuse it.
            assert_eq!(
                resolve_assets_dir(None, &linked),
                Some(linked.join(AUTO_ASSETS_DIR))
            );
            let err = reject_symlinked_roots(&linked.join(AUTO_ASSETS_DIR), &base).unwrap_err();
            assert!(err.contains("symlink"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
