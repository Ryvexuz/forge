//! Read a real GDAL band with a known integer ramp. Exercise the same file
//! through import, the in-session cache, live commands and a new Studio.

use crate::scratch;

use std::{
    fs,
    path::{Path, PathBuf},
};

use desktop_studio::{
    DesktopStudioApp as App,
    geo_real_import::{
        GEO_IMPORTED_TERRAIN_DOC_KEY as KEY, GeoImportConfig,
        LAST_IMPORTED_TERRAIN_GRID_URI as GRID, LAST_IMPORTED_TERRAIN_URI as SOURCE,
        PrintMapOptions, decode_remembered_terrain, encode_remembered_terrain,
        run_geo_real_pipeline,
    },
    project_docs::geo_scene::{GeoLayerMetadata, GeoTerrainExportFlags},
    win32_host::HostEvent,
};
use foundation::{
    json::{JsonValue, parse_json, to_json_canonical},
    sha256::sha256_hex,
};
use gis_core::{
    GeoRaster,
    gdal_native::{GdalDataType, GdalRuntime, RasterSpec},
};

struct Site(PathBuf);
impl Site {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "geo-reference"))
    }
    fn file(&self) -> PathBuf {
        self.0.join("survey.tif")
    }
    fn project(&self) -> PathBuf {
        self.0.join("map.bssession")
    }
    fn import(&self, band: Band) -> App {
        band.write(&self.file());
        let mut app = App::new_cpu_preview();
        let opts = PrintMapOptions {
            width: 480,
            height: 360,
            ..Default::default()
        };
        let (dataset, _, _, summary) = run_geo_real_pipeline(
            &GeoImportConfig::new(self.file(), vec![]),
            &opts,
            &mut app.workspace.context.doc,
        )
        .unwrap();
        let layer =
            GeoLayerMetadata::from_real_dataset(&dataset, &opts, GeoTerrainExportFlags::default())
                .unwrap();
        assert_eq!(layer.crs_label, format!("EPSG:{}", band.epsg));
        assert_eq!(summary.crs_label, layer.crs_label);
        assert!(app.sync_remembered_geo_terrain_doc().unwrap());
        app.save_project_as(&self.project()).unwrap();
        app
    }
    fn open(&self) -> App {
        let mut app = App::new_cpu_preview();
        assert!(
            app.open_project_checked(&self.project())
                .unwrap()
                .is_clean()
        );
        app
    }
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy)]
struct Band {
    epsg: i32,
    height: f64,
    gain: i16,
    hole: bool,
    calibration: Option<(f64, f64)>,
    unit: Option<&'static str>,
}

const PLAIN: Band = Band {
    epsg: 32610,
    height: 20.,
    gain: 1,
    hole: false,
    calibration: None,
    unit: None,
};

impl Band {
    fn write(self, path: &Path) {
        let rt = GdalRuntime::global().unwrap();
        let mut file = rt
            .create_raster(
                "GTiff",
                path,
                RasterSpec {
                    width: 5,
                    height: 4,
                    bands: 1,
                    data_type: GdalDataType::Int16,
                },
                &["COMPRESS=NONE"],
            )
            .unwrap();
        let srs = rt.srs_from_epsg(self.epsg).unwrap();
        file.set_spatial_ref(&srs).unwrap();
        file.set_geo_transform(&[595_600., 20., 0., 5_181_130., 0., -self.height])
            .unwrap();
        {
            let mut band = file.band(1).unwrap();
            let mut pixels: Vec<i16> = (0..20).map(|i| 100 + i * self.gain).collect();
            band.set_nodata_value(-9999.).unwrap();
            if self.hole {
                pixels[0] = -9999;
            }
            if let Some((scale, offset)) = self.calibration {
                band.set_scale(scale).unwrap();
                band.set_offset(offset).unwrap();
            }
            if let Some(unit) = self.unit {
                band.set_unit_type(unit).unwrap();
            }
            band.write_i16(0, 0, 5, 4, &pixels).unwrap();
        }
        file.flush_cache().unwrap();
        file.close().unwrap();
    }
}

fn refused(app: &mut App, name: &str, reason: &str) {
    let before = app.artifact_index().unwrap();
    let err = app
        .run_script_text(&format!("geo_live_terrain {name}"))
        .unwrap_err();
    assert!(err.contains(reason), "{err}");
    assert_eq!(app.artifact_index().unwrap(), before);
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(&format!("geo://terrain/{name}/metadata.json"))
            .is_none()
    );
}

#[test]
fn snapshot_and_reopen_identify_the_same_file_grid_crs_and_assumption() {
    let site = Site::new();
    let mut app = site.import(PLAIN);
    let digest = sha256_hex(&fs::read(site.file()).unwrap());
    let grid = app.workspace.context.doc.db.get_by_uri(GRID).unwrap();
    let grid_digest = sha256_hex(&grid.payload);
    let text = app.project_doc(KEY).unwrap();
    let saved = parse_json(&text).unwrap();
    assert_eq!(saved.get("version").unwrap().as_u64(), Some(2));
    let source = saved.get("source").unwrap();
    assert_eq!(
        source.get("sha256").unwrap().as_str(),
        Some(digest.as_str())
    );
    assert_eq!(
        source.get("grid_sha256").unwrap().as_str(),
        Some(grid_digest.as_str())
    );
    assert_eq!(
        encode_remembered_terrain(&decode_remembered_terrain(&text).unwrap()).unwrap(),
        text
    );
    for bad in [
        text.replace(&digest, "missing"),
        text.replace(&grid_digest, &"z".repeat(64)),
        text.replace("\"version\":2", "\"version\":1"),
        text.replace("\"source\":{", "\"source\":{\"unknown\":1,"),
    ] {
        assert_ne!(bad, text);
        assert!(decode_remembered_terrain(&bad).is_err(), "{bad}");
    }

    let cached = app.run_geo_live_terrain("snapshot", None).unwrap();
    assert!(cached.contains("identity=cache"), "{cached}");
    let mut fresh = site.open();
    let reloaded = fresh.run_geo_live_terrain("verified", None).unwrap();
    assert!(reloaded.contains("identity=verified"), "{reloaded}");
    for reply in [cached, reloaded] {
        for field in [
            "crs=EPSG:32610",
            "samples=raw",
            "unit=assumed_m",
            "relief_m=19.000",
            &digest,
        ] {
            assert!(reply.contains(field), "{field} missing in {reply}");
        }
    }
    assert_eq!(fresh.project_doc(KEY).unwrap(), text);
}

#[test]
fn cold_open_rejects_same_size_replacement_and_does_not_rebind_on_explicit_override() {
    let site = Site::new();
    let mut app = site.import(PLAIN);
    let original = fs::read(site.file()).unwrap();
    let stamp = fs::metadata(site.file()).unwrap().modified().unwrap();
    let changed = Band { gain: 2, ..PLAIN };
    changed.write(&site.file());
    fs::File::options()
        .write(true)
        .open(site.file())
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let other = fs::read(site.file()).unwrap();
    assert_eq!(original.len(), other.len());
    assert_ne!(original, other);
    let cache = app.run_geo_live_terrain("held", None).unwrap();
    assert!(cache.contains("relief_m=19.000"), "{cache}");
    let mut cold = site.open();
    let prior = cold.project_doc(KEY).unwrap();
    refused(&mut cold, "wrong", "changed");
    let explicit = cold
        .run_geo_live_terrain("override", Some(&site.file()))
        .unwrap();
    assert!(explicit.contains("relief_m=38.000"), "{explicit}");
    assert!(explicit.contains(&sha256_hex(&other)), "{explicit}");
    assert_eq!(cold.project_doc(KEY).unwrap(), prior);
    refused(&mut cold, "still_wrong", "changed");
    fs::write(site.file(), original).unwrap();
    assert!(
        cold.run_geo_live_terrain("restored", None)
            .unwrap()
            .contains("relief_m=19.000")
    );
    fs::remove_file(site.file()).unwrap();
    refused(&mut site.open(), "missing", "survey");
}

#[test]
fn f7_refresh_is_bound_to_the_selected_reference_and_exact_revision() {
    let site = Site::new();
    let mut app = site.import(PLAIN);
    let saved = app.project_doc(KEY).unwrap();
    Band { gain: 2, ..PLAIN }.write(&site.file());
    let digest = sha256_hex(&fs::read(site.file()).unwrap());
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    assert_eq!(app.project_doc(KEY).unwrap(), saved);
    let refreshed = app.run_geo_live_terrain("refreshed", None).unwrap();
    assert!(refreshed.contains("relief_m=38.000"), "{refreshed}");
    assert!(refreshed.contains("identity=refreshed"), "{refreshed}");
    assert!(refreshed.contains(&digest), "{refreshed}");
    assert!(app.mode_status.contains("F7"), "{}", app.mode_status);
    assert!(app.workspace.context.doc.db.get_by_uri(GRID).is_none());
    assert_eq!(app.project_doc(KEY).unwrap(), saved);
    refused(&mut site.open(), "cold", "changed");
    Band { gain: 3, ..PLAIN }.write(&site.file());
    refused(&mut app, "after_refresh", "changed");
    app.run_script_text(&format!("load_session \"{}\"", site.project().display()))
        .unwrap();
    refused(&mut app, "automatic", "changed");
}

#[test]
fn same_name_same_shape_cache_cannot_substitute_different_samples() {
    let site = Site::new();
    let mut app = site.import(PLAIN);
    let db = &mut app.workspace.context.doc.db;
    let old = db.get_by_uri(GRID).unwrap().clone();
    let mut swapped = old.payload.to_vec();
    let end = swapped.len();
    swapped[end - 8..].copy_from_slice(&501_f64.to_le_bytes());
    db.upsert(GRID, old.kind, swapped, old.metadata);
    refused(&mut app, "wrong_cache", "grid");
}

#[test]
fn unsupported_inputs_remain_refused_even_beside_a_same_name_cache() {
    let site = Site::new();
    let original = site.import(PLAIN);
    let old = original
        .workspace
        .context
        .doc
        .db
        .get_by_uri(GRID)
        .unwrap()
        .clone();
    for (input, reason) in [
        (
            Band {
                hole: true,
                ..PLAIN
            },
            "NODATA",
        ),
        (
            Band {
                height: 40.,
                ..PLAIN
            },
            "square",
        ),
        (
            Band {
                epsg: 2927,
                ..PLAIN
            },
            "non-metric",
        ),
    ] {
        let other = Site::new();
        let mut app = other.import(input);
        let info = app.remembered_geo_terrain().unwrap().unwrap();
        assert!(
            info.adapter_error
                .as_deref()
                .is_some_and(|msg| msg.contains(reason)),
            "{info:?}"
        );
        app.workspace.context.doc.db.upsert(
            GRID,
            old.kind,
            old.payload.to_vec(),
            old.metadata.clone(),
        );
        refused(&mut app, "warm", reason);
        refused(&mut other.open(), "cold", reason);
    }
}

#[test]
fn raw_nodata_precedes_scale_and_offset_and_unsupported_heights_are_not_published() {
    let site = Site::new();
    let mut app = site.import(PLAIN);
    let db = app.workspace.context.doc.db.clone();
    let saved = app.project_doc(KEY);
    for (band, reason) in [
        (
            Band {
                calibration: Some((0.5, -20.)),
                unit: Some("m"),
                hole: true,
                ..PLAIN
            },
            "scale=0.5",
        ),
        (
            Band {
                unit: Some("ft"),
                ..PLAIN
            },
            "unit=ft",
        ),
    ] {
        let path = site.0.join("units.tif");
        band.write(&path);
        let view = GeoRaster::open_calibrated(&path).unwrap();
        assert_eq!(view.unit_type(), band.unit);
        if band.hole {
            assert_eq!(view.value_at(0, 0), None);
            assert_eq!(view.raw_raster().min_max_elevation(), Some((101., 119.)));
            assert_eq!(view.min_max_value(), Some((30.5, 39.5)));
        }
        let err = app.import_dem_from_path(&path).unwrap_err();
        assert!(
            err.contains(reason) && err.contains("raw") && err.contains("calibrated"),
            "{err}"
        );
        if band.hole {
            assert!(
                err.contains("offset=-20") && err.contains("30.5") && err.contains("39.5"),
                "{err}"
            );
        }
        let err = app
            .run_geo_live_terrain("bad_units", Some(&path))
            .unwrap_err();
        assert!(err.contains(reason), "{err}");
        for uri in [
            SOURCE,
            GRID,
            "geo://maps/units_print.svg",
            "geo://levels/units.bslevel",
            "geo://terrain/bad_units/metadata.json",
        ] {
            assert_eq!(
                app.workspace.context.doc.db.get_by_uri(uri),
                db.get_by_uri(uri),
                "{uri}"
            );
        }
        assert_eq!(app.project_doc(KEY), saved);
    }
}

#[test]
fn declared_metres_are_distinct_from_an_assumed_raw_band() {
    let site = Site::new();
    Band {
        unit: Some("metre"),
        ..PLAIN
    }
    .write(&site.file());
    let mut app = App::new_cpu_preview();
    app.save_project_as(&site.project()).unwrap();
    app.import_dem_from_path(&site.file()).unwrap();
    assert!(
        app.mode_status.contains("EPSG:32610") && app.mode_status.contains("raw"),
        "{}",
        app.mode_status
    );
    app.save_project().unwrap();
    let reply = site.open().run_geo_live_terrain("declared", None).unwrap();
    assert!(
        reply.contains("unit=metre") && reply.contains("samples=raw"),
        "{reply}"
    );
}

#[test]
fn v1_reference_round_trips_without_inventing_an_original_digest() {
    let site = Site::new();
    PLAIN.write(&site.file());
    let path =
        to_json_canonical(&JsonValue::String(site.file().to_str().unwrap().to_owned())).unwrap();
    let old = format!(
        r#"{{"adapter_error":null,"crs":"EPSG:32610","dem_path":{path},"dims":[5,4],"format":"broadsword.geo_imported_terrain","name":"survey","target_crs":null,"version":1}}"#
    );
    assert_eq!(
        encode_remembered_terrain(&decode_remembered_terrain(&old).unwrap()).unwrap(),
        old
    );
    let mut app = App::new_cpu_preview();
    app.set_project_doc(KEY, old.clone()).unwrap();
    app.save_project_as(&site.project()).unwrap();
    let mut fresh = site.open();
    let reply = fresh.run_geo_live_terrain("legacy", None).unwrap();
    assert!(reply.contains("identity=legacy_unverified"), "{reply}");
    assert!(
        fresh.mode_status.contains("unverified"),
        "{}",
        fresh.mode_status
    );
    assert_eq!(fresh.project_doc(KEY).unwrap(), old);
    Band {
        epsg: 3857,
        ..PLAIN
    }
    .write(&site.file());
    refused(&mut fresh, "wrong_crs", "CRS");
}

#[test]
fn a_late_file_is_not_the_revision_selected_by_f7() {
    let site = Site::new();
    let mut app = site.import(PLAIN);
    Band { gain: 2, ..PLAIN }.write(&site.file());
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    // A different file appears between the explicit refresh and the
    // first live command. Give it a distinct timestamp even on coarse disks.
    fs::remove_file(site.file()).unwrap();
    Band { gain: 3, ..PLAIN }.write(&site.file());
    fs::File::options()
        .write(true)
        .open(site.file())
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
        .unwrap();
    refused(&mut app, "late_replacement", "changed");

    fs::remove_file(site.file()).unwrap();
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    Band { gain: 2, ..PLAIN }.write(&site.file());
    refused(&mut app, "late_arrival", "changed");

    // An explicit refresh still checks the actual band's units.
    Band {
        unit: Some("ft"),
        ..PLAIN
    }
    .write(&site.file());
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    refused(&mut app, "feet", "unit=ft");
}

#[test]
fn f7_does_not_authorize_a_new_reference_supplied_by_the_incoming_project() {
    let site = Site::new();
    let other = Site::new();
    let mut app = site.import(PLAIN);
    let replacement = other.import(PLAIN);
    // Same raster name, samples, CRS and shape but another project and path.
    fs::copy(other.project(), site.project()).unwrap();
    Band { gain: 2, ..PLAIN }.write(&other.file());
    app.handle_event(HostEvent::QuickLoadSession).unwrap();
    assert_eq!(app.project_doc(KEY), replacement.project_doc(KEY));
    refused(&mut app, "incoming", "changed");
}
