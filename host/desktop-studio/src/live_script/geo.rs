//! Choose and render explicit, remembered or generated terrain.

use std::path::Path;

use asset_db::AssetDb;

use super::{LiveOutput, LiveRun, run_name};
use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::geo_real_import::{
    self, GEO_IMPORTED_TERRAIN_DOC_KEY, RememberedGeoTerrain, TerrainReference,
};
use crate::geo_terrain_bridge::{self, GeoTerrainSpec};
use crate::iw6_script::clean;
use crate::live_adapters::geo_terrain::{
    self, DEFAULT_PRESET_GRID_DIM, ImportedTerrain, PresetTerrain,
};
use crate::live_runs::LiveFile;
use crate::project_docs::portable::sources::{project_folder, stored_form};
use crate::session::StudioSessionData;

enum GeoRunSource {
    Raster {
        imported: Option<String>,
        identity: RasterIdentity,
        reference: Option<TerrainReference>,
    },
    Preset(String),
}

enum RasterIdentity {
    File,
    Cache,
    Verified,
    Refreshed,
    Legacy,
}

impl RasterIdentity {
    fn labels(&self) -> (&'static str, &'static str) {
        match self {
            Self::File => ("file", "Selected file"),
            Self::Cache => ("cache", "Imported snapshot"),
            Self::Verified => ("verified", "Verified file"),
            Self::Refreshed => (
                "refreshed",
                "F7 refreshed file · reimport to save the new reference",
            ),
            Self::Legacy => (
                "legacy_unverified",
                "Legacy reference · original file unverified",
            ),
        }
    }
}

pub(super) fn prepare_geo_terrain(
    app: &DesktopStudioApp,
    name: &str,
    dem: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    if let Some(dem) = dem {
        let file = LiveFile::capture(app, Path::new(dem))?;
        return Ok(terrain_run(name, move || {
            let (grid, source) =
                file.read(|path| geo_real_import::read_live_dem(path, None, None))?;
            Ok((
                grid,
                GeoRunSource::Raster {
                    imported: None,
                    identity: RasterIdentity::File,
                    reference: Some(source),
                },
            ))
        }));
    }
    if let Some(remembered) = app.remembered_geo_terrain()? {
        remembered.check_supported()?;
        let imported = Some(remembered.name.clone());
        if let Some(grid) = geo_real_import::last_imported_terrain_grid(&app.workspace.context.doc)?
            && grid.asset_name == remembered.name
        {
            // A cached warp is the original snapshot even when its backing
            // file is offline. Never identify it as today's file contents.
            return Ok(terrain_run(name, move || {
                remembered.check_cached_grid(&grid)?;
                let identity = if remembered.source.is_some() {
                    RasterIdentity::Cache
                } else {
                    RasterIdentity::Legacy
                };
                Ok((
                    grid,
                    GeoRunSource::Raster {
                        imported,
                        identity,
                        reference: remembered.source,
                    },
                ))
            }));
        }
        let file = LiveFile::capture(app, &remembered.dem_path)
            .map_err(|e| format!("cannot reload imported terrain '{}': {e}", remembered.name))?;
        let refresh = file.terrain_refresh(app);
        return Ok(terrain_run(name, move || {
            let (grid, current) = file.read(|path| {
                geo_real_import::read_live_dem(path, Some(&remembered), refresh.as_deref())
            })?;
            let identity = match &remembered.source {
                None => RasterIdentity::Legacy,
                Some(saved) if *saved == current => RasterIdentity::Verified,
                Some(_) => RasterIdentity::Refreshed,
            };
            Ok((
                grid,
                GeoRunSource::Raster {
                    imported,
                    identity,
                    reference: Some(current),
                },
            ))
        }));
    }
    let geo = &app.workspace.interactive.geo;
    let preset = PresetTerrain {
        asset_name: name.clone(),
        preset_name: geo.preset_name().to_owned(),
        elevation_scale: f64::from(geo.elevation_scale),
        seed: geo.seed,
        ncols: DEFAULT_PRESET_GRID_DIM,
        nrows: DEFAULT_PRESET_GRID_DIM,
    };
    geo_terrain::validate_preset_terrain(&preset).map_err(|e| e.to_string())?;
    Ok(terrain_run(name, move || {
        let grid = geo_terrain::terrain_from_preset(&preset).map_err(|e| e.to_string())?;
        Ok((grid, GeoRunSource::Preset(preset.preset_name)))
    }))
}

fn terrain_run(
    name: String,
    load: impl FnOnce() -> Result<(ImportedTerrain, GeoRunSource), String> + Send + 'static,
) -> LiveRun {
    LiveRun {
        area: "geo",
        name: name.clone(),
        bridge: Box::new(move |ctx, dir, db| {
            ctx.live_step(0.02, "preparing terrain grid")?;
            let (mut terrain, source) = load()?;
            terrain.asset_name = name;
            let spec = geo_terrain::geo_terrain_spec!(geo_terrain_bridge, terrain);
            run_geo_terrain(ctx, &spec, &source, dir.begin()?, db)
        }),
    }
}

fn run_geo_terrain(
    ctx: &BridgeJobContext<'_>,
    spec: &GeoTerrainSpec,
    source: &GeoRunSource,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "building terrain mesh and maps")?;
    let out =
        geo_terrain_bridge::run_geo_terrain_bridge(spec, dir, db).map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting terrain artifacts")?;
    let files = out.artifacts;
    let base_reply = format!(
        "mesh={};metadata={};cells={}x{};triangles={};relief_m={:.3}",
        files.mesh_uri,
        files.metadata_uri,
        out.ncols,
        out.nrows,
        out.mesh.triangle_count,
        out.elevation_stats.relief_m
    );
    let (reply, status) = match source {
        GeoRunSource::Raster {
            imported,
            identity,
            reference,
        } => {
            let (source, label) = match imported {
                Some(name) => (
                    format!("source=imported;imported={}", clean(name)),
                    format!(" (imported {name})"),
                ),
                None => ("source=file".to_owned(), String::new()),
            };
            let (state, description) = identity.labels();
            let unit = reference.as_ref().and_then(|r| r.raw_unit.as_deref());
            let mut reply = format!(
                "{base_reply};{source};identity={state};crs={};samples=raw;unit={};scale=1;offset=0",
                clean(&spec.crs),
                unit.unwrap_or("assumed_m"),
            );
            if let Some(reference) = reference {
                reply.push_str(&format!(
                    ";source_crs={};source_sha256={}",
                    clean(&reference.source_crs),
                    reference.sha256
                ));
            }
            let height = if unit.is_some() {
                "raw m declared"
            } else {
                "raw m assumed"
            };
            let status = format!(
                "{description} · {} · {height} · Live terrain {}{label} · {}x{} cells, {:.1} m relief",
                spec.crs, out.asset_name, out.ncols, out.nrows, out.elevation_stats.relief_m
            );
            (reply, status)
        }
        GeoRunSource::Preset(preset_name) => (
            format!(
                "{base_reply};source=preset;preset={};origin=synthetic;cellsize_m={}",
                clean(preset_name),
                out.cellsize_m
            ),
            format!(
                "Live terrain with synthetic origin · {} (preset {}, no imported terrain) · {}x{} cells at {} m, {:.1} m relief",
                out.asset_name,
                preset_name,
                out.ncols,
                out.nrows,
                out.cellsize_m,
                out.elevation_stats.relief_m
            ),
        ),
    };
    Ok(LiveOutput {
        reply,
        status,
        files: vec![
            (files.mesh_uri, files.mesh_path),
            (files.png_uri, files.png_path),
            (files.csv_uri, files.csv_path),
            (files.metadata_uri, files.metadata_path),
        ],
    })
}

impl DesktopStudioApp {
    /// Returns metadata for the last imported real GeoTIFF terrain, checking
    /// the current session's `AssetDb` first and then the saved project
    /// document (`geo_imported_terrain`) when reopened from disk.
    pub fn remembered_geo_terrain(&self) -> Result<Option<RememberedGeoTerrain>, String> {
        if let Some(info) = geo_real_import::last_imported_terrain(&self.workspace.context.doc)? {
            return Ok(Some(info));
        }
        match self.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY) {
            Some(payload) => self.decode_terrain_doc(&payload).map(Some),
            None => Ok(None),
        }
    }

    /// Reads the terrain document. A relative DEM path, as a portable export
    /// writes it, is relative to the project's folder.
    pub(crate) fn decode_terrain_doc(&self, payload: &str) -> Result<RememberedGeoTerrain, String> {
        let mut info = geo_real_import::decode_remembered_terrain(payload)?;
        if info.dem_path.is_relative()
            && let Some(folder) = self.project_path().and_then(|p| project_folder(&p))
        {
            info.dem_path = folder.join(&info.dem_path);
        }
        Ok(info)
    }

    /// Prepares the terrain document in `data` for a project written to
    /// `destination`. A portable copy beside it is stored by relative path.
    /// Any other relative path is made absolute before it would change meaning.
    pub(crate) fn rebase_terrain_doc(
        &self,
        data: &mut StudioSessionData,
        destination: &Path,
    ) -> Result<(), String> {
        let Some(payload) = data.studio_doc(GEO_IMPORTED_TERRAIN_DOC_KEY) else {
            return Ok(());
        };
        // An unreadable document is saved as it is, and reported on use.
        let Ok(mut info) = self.decode_terrain_doc(payload) else {
            return Ok(());
        };
        let Ok(saved) = geo_real_import::decode_remembered_terrain(payload) else {
            return Ok(());
        };
        let folder = project_folder(destination);
        let copy = match &folder {
            Some(folder) => stored_form(&self.artifact_index()?, folder, &info.dem_path),
            None => None,
        };
        if let Some(copy) = copy {
            info.dem_path = copy.into();
        } else if saved.dem_path.is_relative()
            && folder == self.project_path().and_then(|p| project_folder(&p))
        {
            return Ok(());
        }
        if info.dem_path != saved.dem_path {
            let text = geo_real_import::encode_remembered_terrain(&info)?;
            data.studio_docs
                .insert(GEO_IMPORTED_TERRAIN_DOC_KEY.to_owned(), text);
        }
        Ok(())
    }

    /// Returns `true` when a real terrain has been imported in this session or
    /// remembered in the open project.
    #[must_use]
    pub fn has_imported_geo_terrain(&self) -> bool {
        self.remembered_geo_terrain().ok().flatten().is_some()
    }

    /// Stages the last imported terrain metadata into the open project's
    /// studio documents so it survives project save and reopen.
    pub fn sync_remembered_geo_terrain_doc(&mut self) -> Result<bool, String> {
        let Some(info) = geo_real_import::last_imported_terrain(&self.workspace.context.doc)?
        else {
            return Ok(false);
        };
        let encoded = geo_real_import::encode_remembered_terrain(&info)?;
        self.set_project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY, encoded)?;
        Ok(true)
    }

    /// Runs `geo_live_terrain` on an explicit GeoTIFF path, the last imported
    /// terrain by default, or Geo Studio's active preset when none was imported.
    pub fn run_geo_live_terrain(
        &mut self,
        name: &str,
        dem: Option<&Path>,
    ) -> Result<String, String> {
        let dem_str = dem
            .map(|p| {
                p.to_str()
                    .ok_or_else(|| format!("DEM path is not valid UTF-8: {}", p.display()))
            })
            .transpose()?;
        let run = prepare_geo_terrain(self, name, dem_str.as_ref())?;
        self.run_live_with_file(run, dem)
    }
}
