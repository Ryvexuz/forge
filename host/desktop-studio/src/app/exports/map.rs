use std::path::{Path, PathBuf};

use super::{write_scratch_bytes, write_scratch_text};
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{
    check_parent_folder, check_writable_target, target_exists, write_bytes_atomic,
};
use crate::{DesktopStudioApp, capability_pipeline, geo_real_import};

impl DesktopStudioApp {
    /// Returns `true` when an imported real GeoTIFF terrain is currently open in Geo Studio.
    #[must_use]
    pub fn has_imported_geo_dataset(&self) -> bool {
        self.imported_geo_dataset.is_some()
    }

    /// Returns the currently open imported real GeoTIFF dataset (with any added vector overlays).
    #[must_use]
    pub fn imported_geo_dataset(&self) -> Option<&geo_real_import::GeoRealDataset> {
        self.imported_geo_dataset.as_ref()
    }

    /// Sets or clears the user-specified print map title.
    pub fn set_geo_print_title(&mut self, title: Option<String>) {
        self.geo_print_settings.title = title.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
    }

    /// Sets or clears the user-specified print map subtitle.
    pub fn set_geo_print_subtitle(&mut self, subtitle: Option<String>) {
        self.geo_print_settings.subtitle = subtitle.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
    }

    /// Sets or clears the user-specified print map data credit line.
    pub fn set_geo_print_credit(&mut self, credit: Option<String>) {
        self.geo_print_settings.data_credit = credit.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        });
    }

    /// Sets the print export resolution in DPI (`72..=600`, default `300`).
    pub fn set_geo_print_dpi(&mut self, dpi: u32) -> Result<(), String> {
        geo_real_import::validate_print_dpi(dpi)?;
        self.geo_print_settings.dpi = dpi;
        Ok(())
    }

    /// Resolves the default human-readable map title: project name if a project is open,
    /// else authored scene/level name if set, else humanized DEM dataset name.
    pub(crate) fn default_geo_map_title(&self) -> String {
        if let Some(project) = self.project_path()
            && let Some(stem) = project.file_stem().and_then(|s| s.to_str())
            && !stem.trim().is_empty()
        {
            return geo_real_import::humanize_map_title(stem);
        }
        if let Some(level_name) = self.authored_level_name.as_deref() {
            let trimmed = level_name.trim();
            if !trimmed.is_empty() && trimmed != "studio_level" {
                return geo_real_import::humanize_map_title(trimmed);
            }
        }
        if let Some(ds) = self.imported_geo_dataset.as_ref() {
            return geo_real_import::humanize_map_title(&ds.name);
        }
        geo_real_import::humanize_map_title(self.workspace.interactive.geo.preset_name())
    }

    /// Builds `PrintMapOptions` combining user sheet settings, project/scene default title,
    /// and chosen DPI (300 dpi by default).
    #[must_use]
    pub fn geo_print_options(&self) -> geo_real_import::PrintMapOptions {
        let mut opts = geo_real_import::PrintMapOptions::with_dpi(self.geo_print_settings.dpi)
            .unwrap_or_default();
        opts.title = Some(
            self.geo_print_settings
                .title
                .clone()
                .unwrap_or_else(|| self.default_geo_map_title()),
        );
        opts.subtitle = self.geo_print_settings.subtitle.clone();
        opts.data_credit = self.geo_print_settings.data_credit.clone();
        opts
    }

    /// Exports the open imported terrain (with its overlays) as print-ready SVG + PNG when
    /// imported terrain is open, or the active synthetic Geo DEM preset as `.svg` otherwise.
    pub fn export_geo_svg_to_path(&mut self, out_path: &Path) -> Result<(PathBuf, String), String> {
        self.export_geo_svg_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_geo_svg_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, String), String> {
        if self.imported_geo_dataset.is_some() {
            return self.export_imported_geo_map_to_path_with_options(
                out_path,
                create_missing_parents,
                allow_overwrite,
            );
        }
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let svg = self.publish_preset_svg(|bytes| {
            write_bytes_atomic(out_path, bytes, create_missing_parents, allow_overwrite)
        })?;
        Ok((out_path.to_path_buf(), svg))
    }

    fn export_imported_geo_map_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, String), String> {
        let dataset = self
            .imported_geo_dataset
            .clone()
            .ok_or_else(|| "No imported terrain is open".to_string())?;
        let png_path = out_path.with_extension("png");
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        check_writable_target(&png_path)?;
        if !allow_overwrite {
            if target_exists(out_path) {
                return Err(format!(
                    "Target exists — refusing to overwrite {}",
                    out_path.display()
                ));
            }
            if target_exists(&png_path) {
                return Err(format!(
                    "Target exists — refusing to overwrite {}",
                    png_path.display()
                ));
            }
        }
        let print_opts = self.geo_print_options();
        let svg_existed_before = target_exists(out_path);
        let map = self
            .workspace
            .context
            .doc
            .stage_update(|doc| -> Result<_, String> {
                let map = geo_real_import::export_print_map_and_publish(
                    &dataset,
                    &print_opts,
                    doc,
                )?;
                write_bytes_atomic(
                    out_path,
                    map.svg_text.as_bytes(),
                    create_missing_parents,
                    allow_overwrite,
                )?;
                if let Err(err) = write_bytes_atomic(
                    &png_path,
                    &map.png_bytes,
                    create_missing_parents,
                    allow_overwrite,
                ) {
                    if !svg_existed_before {
                        let _ = std::fs::remove_file(out_path);
                    }
                    return Err(err);
                }
                Ok(map)
            })?;
        self.workspace.interactive.geo.last_svg_bytes = map.svg_text.len();
        if let Some(svg_uri) = map.svg_uri.clone() {
            self.workspace.context.selected_uri = Some(svg_uri);
        }
        self.mode_status = format!(
            "PRINT MAP {} (1:{}, {}, {} dpi, SVG {}B + PNG {}B)",
            dataset.name,
            map.scale_denominator,
            map.paper_name,
            map.dpi,
            map.svg_text.len(),
            map.png_bytes.len()
        );
        Ok((out_path.to_path_buf(), map.svg_text))
    }

    /// The provider builds a level and its map together. Keep the candidate
    /// telemetry, records and subscriber events private until the SVG is on disk.
    fn publish_preset_svg(
        &mut self,
        install: impl FnOnce(&[u8]) -> Result<(), String>,
    ) -> Result<String, String> {
        let mut geo = self.workspace.interactive.geo.clone();
        let preset = geo.preset_name();
        // Direct imports and presets can share a level URI. The remembered
        // terrain metadata and grid have their own identities, so replacing
        // the level does not replace the input used by live terrain runs.
        let level_uri = format!("geo://levels/{preset}.bslevel");
        let replaces_import = self
            .workspace
            .context
            .doc
            .db
            .get_by_uri(&level_uri)
            .is_some_and(|record| {
                record
                    .metadata
                    .get("engine")
                    .is_some_and(|source| source == "gis-core::facade")
            })
            && matches!(self.remembered_geo_terrain(), Ok(Some(info)) if info.name == preset);
        let result = self
            .workspace
            .context
            .doc
            .stage_update(|doc| -> Result<_, String> {
                let result = capability_pipeline::execute_real_geo_deliverable(&mut geo, doc)?;
                install(result.svg_text.as_bytes())?;
                Ok(result)
            })?;
        self.workspace.interactive.geo = geo;
        self.workspace.context.selected_uri = Some(result.svg_uri.clone());
        self.mode_status = format!(
            "SVG {} ({}B, UTM Z{}) from preset {preset}",
            result.svg_uri,
            result.svg_text.len(),
            result.utm_zone
        );
        if replaces_import {
            self.mode_status.push_str(
                ". Replaced the imported level record. The remembered terrain is unchanged.",
            );
        }
        Ok(result.svg_text)
    }

    /// Exports the active Geo DEM preset via `domains/geo/gis-core` as a print-ready contour `.svg`
    /// sheet into scratch and `AssetDb` (or the open imported terrain as SVG + PNG into scratch).
    pub fn export_geo_svg_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        let name = self
            .imported_geo_dataset
            .as_ref()
            .map_or_else(
                || self.workspace.interactive.geo.preset_name().to_owned(),
                |ds| ds.name.clone(),
            );
        let out_path = resolve_scratch_file(&format!("{name}_map.svg"));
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

    /// Adds an OSM, GeoJSON, or GeoPackage vector overlay file to the currently open imported
    /// terrain. A bad, empty, or non-overlapping overlay reports an error and leaves the open
    /// map, level, and `AssetDb` unchanged.
    pub fn add_geo_overlay_from_path(
        &mut self,
        path: &Path,
    ) -> Result<geo_real_import::GeoRealImportSummary, String> {
        let current = self
            .imported_geo_dataset
            .as_ref()
            .ok_or_else(|| "Import a GeoTIFF DEM first before adding an overlay".to_string())?;
        let (updated, added_features) = geo_real_import::append_vector_overlay(current, path)?;
        let print_opts = self.geo_print_options();
        let (map, handoff, accuracy) = self
            .workspace
            .context
            .doc
            .stage_update(|doc| -> Result<_, String> {
                let map = geo_real_import::export_print_map_and_publish(
                    &updated,
                    &print_opts,
                    doc,
                )?;
                let handoff = geo_real_import::build_game_terrain_handoff(&updated, doc)?;
                let session = geo_real_import::create_game_runtime_session(&handoff);
                let accuracy = geo_real_import::verify_terrain_elevation_accuracy(
                    &updated,
                    &handoff,
                    &session,
                    17,
                    0.1,
                )?;
                write_scratch_text(&format!("{}_print.svg", updated.name), &map.svg_text)?;
                write_scratch_bytes(&format!("{}_print.png", updated.name), &map.png_bytes)?;
                Ok((map, handoff, accuracy))
            })?;
        self.apply_playable_level(&handoff.level)?;
        let summary = geo_real_import::GeoRealImportSummary {
            name: updated.name.clone(),
            dims: (updated.raster.width(), updated.raster.height()),
            crs_label: updated.raster.crs_definition().to_owned(),
            min_elevation_m: updated.min_elevation_m,
            max_elevation_m: updated.max_elevation_m,
            overlay_features: updated.overlays.len(),
            svg_uri: map.svg_uri.clone().unwrap_or_default(),
            png_uri: map.png_uri.clone().unwrap_or_default(),
            level_uri: handoff.level_uri.clone(),
            svg_bytes: map.svg_text.len(),
            png_bytes: map.png_bytes.len(),
            max_terrain_err_m: accuracy.max_abs_err_m,
        };
        self.workspace.interactive.geo.loaded_dem_name = summary.name.clone();
        self.workspace.interactive.geo.last_dem_dims = summary.dims;
        self.workspace.interactive.geo.last_svg_bytes = summary.svg_bytes;
        self.workspace.context.selected_uri = Some(summary.svg_uri.clone());
        self.mode_status = format!(
            "OVERLAY +{} ({} total) on {} · 1:{}",
            added_features, summary.overlay_features, summary.name, map.scale_denominator
        );
        self.imported_geo_dataset = Some(updated);
        Ok(summary)
    }

    /// Imports a real GeoTIFF DEM + OSM/GeoJSON vector dataset via `gis_core::facade`,
    /// renders print-ready SVG + PNG cartography via `vector2d`, hands off the real DEM
    /// heightfield into `game-runtime` and the studio terrain, and publishes `AssetDb` records.
    pub fn import_real_geo_and_export_map(
        &mut self,
        config: &geo_real_import::GeoImportConfig,
    ) -> Result<geo_real_import::GeoRealImportSummary, String> {
        let mut print_opts = self.geo_print_options();
        if self.geo_print_settings.title.is_none()
            && self.project_path().is_none()
            && self
                .authored_level_name
                .as_deref()
                .is_none_or(|n| n.trim().is_empty() || n == "studio_level")
        {
            print_opts.title = Some(geo_real_import::humanize_map_title(&config.name));
        }
        let (dataset, _map, handoff, summary) = self
            .workspace
            .context
            .doc
            .stage_update(|doc| -> Result<_, String> {
                let (dataset, map, handoff, summary) = geo_real_import::run_geo_real_pipeline(
                    config,
                    &print_opts,
                    doc,
                )?;
                write_scratch_text(&format!("{}_print.svg", summary.name), &map.svg_text)?;
                write_scratch_bytes(&format!("{}_print.png", summary.name), &map.png_bytes)?;
                Ok((dataset, map, handoff, summary))
            })?;
        self.apply_playable_level(&handoff.level)?;
        self.workspace.interactive.geo.loaded_dem_name = summary.name.clone();
        self.workspace.interactive.geo.last_dem_dims = summary.dims;
        self.workspace.interactive.geo.last_svg_bytes = summary.svg_bytes;
        self.workspace.context.selected_uri = Some(summary.svg_uri.clone());
        if let Err(err) = self.sync_remembered_geo_terrain_doc() {
            self.mode_status = format!(
                "REAL GEO {} imported, but could not stage terrain reference for save: {err}",
                summary.name
            );
            return Err(err);
        }
        self.mode_status = format!(
            "REAL GEO {} · {} · {} ({}x{}, {} ovl, err {:.3}m)",
            summary.crs_label,
            dataset.raw_height_label(),
            summary.name,
            summary.dims.0,
            summary.dims.1,
            summary.overlay_features,
            summary.max_terrain_err_m
        );
        self.imported_geo_dataset = Some(dataset);
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_destination_change_after_rendering_does_not_commit_the_candidate() {
        let dir = crate::scratch::create_dir(std::env::temp_dir(), "geo-publication");
        let mut app = DesktopStudioApp::new_cpu_preview();
        let original = dir.join("previous.svg");
        let (_, first) = app.export_geo_svg_to_path(&original).unwrap();
        app.workspace.interactive.geo.seed = 2027;
        let status = app.mode_status.clone();
        let selection = app.workspace.context.selected_uri.clone();
        let previous = app.workspace.context.doc.db.clone();
        let count = app.workspace.interactive.geo.last_svg_bytes;
        for overwrite in [false, true] {
            let path = dir.join(if overwrite {
                "directory.svg"
            } else {
                "other.svg"
            });
            assert!(!path.exists());
            let err = app
                .publish_preset_svg(|svg| {
                    assert_ne!(svg, first.as_bytes());
                    if overwrite {
                        fs::create_dir(&path).unwrap();
                        fs::write(path.join("notes"), b"foreign").unwrap();
                    } else {
                        fs::write(&path, b"foreign").unwrap();
                    }
                    write_bytes_atomic(&path, svg, false, overwrite)
                })
                .unwrap_err();
            if overwrite {
                assert!(err.contains("directory"), "{err}");
                assert_eq!(fs::read(path.join("notes")).unwrap(), b"foreign");
            } else {
                assert!(err.contains("refusing to overwrite"), "{err}");
                assert_eq!(fs::read(path).unwrap(), b"foreign");
            }
            assert_eq!(fs::read_to_string(&original).unwrap(), first);
            assert_eq!(app.mode_status, status);
            assert_eq!(app.workspace.context.selected_uri, selection);
            assert_eq!(app.workspace.interactive.geo.last_svg_bytes, count);
            for old in previous.records() {
                assert_eq!(app.workspace.context.doc.db.get(old.id), Some(old));
            }
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        fs::remove_dir_all(dir).unwrap();
    }
}
