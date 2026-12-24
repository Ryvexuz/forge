//! Choose and render explicit, remembered or generated terrain.

use std::path::Path;

use asset_db::AssetDb;

use super::{LiveOutput, LiveRun, run_name};
use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::geo_real_import::{self, GEO_IMPORTED_TERRAIN_DOC_KEY, RememberedGeoTerrain};
use crate::geo_terrain_bridge::{self, GeoTerrainSpec};
use crate::iw6_script::clean;
use crate::live_adapters::geo_terrain::{self, DEFAULT_PRESET_GRID_DIM, PresetTerrain};

enum GeoRunSource {
    File,
    Imported(String),
    Preset(String),
}

pub(super) fn prepare_geo_terrain(
    app: &DesktopStudioApp,
    name: &str,
    dem: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let (spec, source) = if let Some(dem) = dem {
        let mut terrain =
            geo_terrain::terrain_from_geotiff_path(Path::new(dem)).map_err(|e| e.to_string())?;
        terrain.asset_name.clone_from(&name);
        (
            geo_terrain::geo_terrain_spec!(geo_terrain_bridge, terrain),
            GeoRunSource::File,
        )
    } else if let Some(remembered) = app.remembered_geo_terrain()? {
        let cached_grid = geo_real_import::last_imported_terrain_grid(&app.workspace.context.doc)?;
        let mut terrain = geo_real_import::load_terrain_from_remembered(&remembered, cached_grid)?;
        terrain.asset_name.clone_from(&name);
        (
            geo_terrain::geo_terrain_spec!(geo_terrain_bridge, terrain),
            GeoRunSource::Imported(remembered.name),
        )
    } else {
        let geo = &app.workspace.interactive.geo;
        let preset_name = geo.preset_name().to_owned();
        let preset = PresetTerrain {
            asset_name: name.clone(),
            preset_name: preset_name.clone(),
            elevation_scale: f64::from(geo.elevation_scale),
            seed: geo.seed,
            ncols: DEFAULT_PRESET_GRID_DIM,
            nrows: DEFAULT_PRESET_GRID_DIM,
        };
        let terrain = geo_terrain::terrain_from_preset(&preset).map_err(|e| e.to_string())?;
        (
            geo_terrain::geo_terrain_spec!(geo_terrain_bridge, terrain),
            GeoRunSource::Preset(preset_name),
        )
    };
    Ok(LiveRun {
        area: "geo",
        name,
        bridge: Box::new(move |ctx, dir, db| run_geo_terrain(ctx, &spec, &source, dir, db)),
    })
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
        GeoRunSource::File => (
            base_reply,
            format!(
                "Live terrain {}: {}x{} cells, {:.1} m relief",
                out.asset_name, out.ncols, out.nrows, out.elevation_stats.relief_m
            ),
        ),
        GeoRunSource::Imported(imported_name) => (
            format!(
                "{base_reply};source=imported;imported={}",
                clean(imported_name)
            ),
            format!(
                "Live terrain {} (imported {}): {}x{} cells, {:.1} m relief",
                out.asset_name, imported_name, out.ncols, out.nrows, out.elevation_stats.relief_m
            ),
        ),
        GeoRunSource::Preset(preset_name) => (
            format!("{base_reply};source=preset;preset={}", clean(preset_name)),
            format!(
                "Live terrain {} (preset {}; no imported terrain): {}x{} cells, {:.1} m relief",
                out.asset_name, preset_name, out.ncols, out.nrows, out.elevation_stats.relief_m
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
            Some(payload) => geo_real_import::decode_remembered_terrain(&payload).map(Some),
            None => Ok(None),
        }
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
