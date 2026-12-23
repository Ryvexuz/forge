use std::path::{Path, PathBuf};

use super::{write_scratch_bytes, write_scratch_text};
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{check_parent_folder, check_writable_target, write_bytes_atomic};
use crate::{DesktopStudioApp, capability_pipeline, geo_real_import};

impl DesktopStudioApp {
    /// Exports the active Geo DEM preset as a print-ready contour `.svg` sheet to a chosen path.
    pub fn export_geo_svg_to_path(&mut self, out_path: &Path) -> Result<(PathBuf, String), String> {
        self.export_geo_svg_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_geo_svg_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, String), String> {
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let geo_res = capability_pipeline::execute_real_geo_deliverable(
            &mut self.workspace.interactive.geo,
            &mut self.workspace.context.doc,
        )?;
        write_bytes_atomic(
            out_path,
            geo_res.svg_text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.workspace.context.selected_uri = Some(geo_res.svg_uri.clone());
        self.mode_status = format!(
            "SVG {} ({}B, UTM Z{})",
            geo_res.svg_uri,
            geo_res.svg_text.len(),
            geo_res.utm_zone
        );
        Ok((out_path.to_path_buf(), geo_res.svg_text))
    }

    /// Exports the active Geo DEM preset via `domains/geo/gis-core` as a print-ready contour `.svg`
    /// sheet into scratch and `AssetDb`.
    pub fn export_geo_svg_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        let preset = self.workspace.interactive.geo.preset_name().to_owned();
        let out_path = resolve_scratch_file(&format!("{preset}_map.svg"));
        self.export_geo_svg_to_path(&out_path)
    }

    /// Imports a real GeoTIFF DEM from a user-chosen path into Studio terrain and `AssetDb`.
    pub fn import_dem_from_path(
        &mut self,
        path: &Path,
    ) -> Result<geo_real_import::GeoRealImportSummary, String> {
        let config = geo_real_import::GeoImportConfig::new(path, Vec::new());
        self.import_real_geo_and_export_map(&config)
    }

    /// Imports a real GeoTIFF DEM + OSM/GeoJSON vector dataset via `gis_core::facade`,
    /// renders print-ready SVG + PNG cartography via `vector2d`, hands off the real DEM
    /// heightfield into `game-runtime` and the studio terrain, and publishes `AssetDb` records.
    pub fn import_real_geo_and_export_map(
        &mut self,
        config: &geo_real_import::GeoImportConfig,
    ) -> Result<geo_real_import::GeoRealImportSummary, String> {
        let (_dataset, map, handoff, summary) = geo_real_import::run_geo_real_pipeline(
            config,
            &geo_real_import::PrintMapOptions::default(),
            &mut self.workspace.context.doc,
        )?;
        self.apply_playable_level(&handoff.level)?;
        self.workspace.interactive.geo.loaded_dem_name = summary.name.clone();
        self.workspace.interactive.geo.last_dem_dims = summary.dims;
        self.workspace.interactive.geo.last_svg_bytes = summary.svg_bytes;
        self.workspace.context.selected_uri = Some(summary.svg_uri.clone());
        let _ = write_scratch_text(&format!("{}_print.svg", summary.name), &map.svg_text);
        let _ = write_scratch_bytes(&format!("{}_print.png", summary.name), &map.png_bytes);
        if let Err(err) = self.sync_remembered_geo_terrain_doc() {
            self.mode_status = format!(
                "REAL GEO {} imported, but could not stage terrain reference for save: {err}",
                summary.name
            );
            return Err(err);
        }
        self.mode_status = format!(
            "REAL GEO {} ({}x{}, {} ovl, err {:.3}m)",
            summary.name,
            summary.dims.0,
            summary.dims.1,
            summary.overlay_features,
            summary.max_terrain_err_m
        );
        Ok(summary)
    }
}
