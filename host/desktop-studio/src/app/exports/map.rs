use std::path::{Path, PathBuf};

use super::{write_scratch_bytes, write_scratch_text};
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{check_parent_folder, check_writable_target, write_bytes_atomic};
use crate::{DesktopStudioApp, capability_pipeline, geo_real_import};

impl DesktopStudioApp {
    /// Exports the active Geo DEM preset as a print-ready contour `.svg` sheet.
    /// The separately imported terrain remains the default for `geo_live_terrain`.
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
        let svg = self.publish_preset_svg(|bytes| {
            write_bytes_atomic(out_path, bytes, create_missing_parents, allow_overwrite)
        })?;
        Ok((out_path.to_path_buf(), svg))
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
        let (dataset, map, handoff, summary) = geo_real_import::run_geo_real_pipeline(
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
            "REAL GEO {} · {} · {} ({}x{}, {} ovl, err {:.3}m)",
            summary.crs_label,
            dataset.raw_height_label(),
            summary.name,
            summary.dims.0,
            summary.dims.1,
            summary.overlay_features,
            summary.max_terrain_err_m
        );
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
