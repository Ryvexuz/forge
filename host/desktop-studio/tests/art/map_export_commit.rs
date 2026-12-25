//! The chosen contour SVG uses Geo's active preset. Real imported maps,
//! remembered terrain and the game heightfield remain independent.
use crate::scratch;

use std::{
    fs,
    path::{Path, PathBuf},
};

use asset_db::AssetDb;
use desktop_studio::{
    DesktopStudioApp as App,
    geo_real_import::{
        GEO_IMPORTED_TERRAIN_DOC_KEY, GeoImportConfig, LAST_IMPORTED_TERRAIN_GRID_URI,
        LAST_IMPORTED_TERRAIN_URI, PrintMapOptions, run_geo_real_pipeline,
    },
    path_requests::{PathRequestKind, PathRequestOutcome, PathRequestPhase},
    project_docs::geo_scene,
};
use gis_core::{DemGrid, facade::GeoRaster};
use live_link::{MaterialSpec, PlayableLevel};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "map-export"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Prior {
    db: AssetDb,
    selection: Option<String>,
    geo: Option<String>,
    import: Option<String>,
    terrain: PlayableLevel,
    dirty: bool,
}

impl Prior {
    fn capture(app: &App) -> Self {
        Self {
            db: app.workspace.context.doc.db.clone(),
            selection: app.workspace.context.selected_uri.clone(),
            geo: geo_scene::capture(app).unwrap(),
            import: app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY),
            terrain: app.export_playable_level("visible"),
            dirty: app.project_is_dirty(),
        }
    }

    fn assert_preserved(&self, app: &App) {
        assert_eq!(app.workspace.context.selected_uri, self.selection);
        assert_eq!(geo_scene::capture(app).unwrap(), self.geo);
        assert_eq!(app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY), self.import);
        assert_eq!(app.export_playable_level("visible"), self.terrain);
        assert_eq!(app.project_is_dirty(), self.dirty);
        let actual = &app.workspace.context.doc.db;
        assert_eq!(actual.asset_count(), self.db.asset_count());
        for record in self.db.records() {
            assert_eq!(actual.get(record.id), Some(record));
            assert_eq!(
                actual.dependencies(record.id),
                self.db.dependencies(record.id)
            );
            assert_eq!(actual.dependents(record.id), self.db.dependents(record.id));
            assert_eq!(actual.provenance(record.id), self.db.provenance(record.id));
        }
    }
}

fn fail_after_encoding(app: &mut App, folder: &Folder) {
    let prior = Prior::capture(app);
    let status = app.mode_status.clone();
    let observer = app.workspace.context.doc.db.subscribe("rejected", None);
    // The sibling staging file is writable, but its final rename cannot use
    // a filename with a NUL. This fails for privileged users too.
    let err = app
        .export_geo_svg_to_path(&folder.0.join("invalid\0.svg"))
        .unwrap_err();
    assert!(err.contains("Failed to write"), "{err}");
    assert_eq!(app.mode_status, status);
    prior.assert_preserved(app);
    assert!(
        app.workspace
            .context
            .doc
            .db
            .drain_events(observer)
            .is_empty()
    );
}

fn verify_file(app: &App, path: &Path, preset: &str) {
    let svg = fs::read_to_string(path).unwrap();
    // The geometry reader deliberately rejects SVG text. Decode the sheet's
    // label elements separately and require both portions to be complete.
    let mut geometry = String::new();
    let mut labels = Vec::new();
    for line in svg.lines() {
        if let Some(tag) = line.strip_prefix("<text ") {
            let (attributes, content) = tag.split_once('>').expect("label start");
            let label = content.strip_suffix("</text>").expect("label end");
            assert!(!label.is_empty() && !label.contains(['<', '>', '&']));
            let mut fields = std::collections::BTreeMap::new();
            for pair in attributes.split_whitespace() {
                let (name, raw) = pair.split_once('=').expect("label attribute");
                let value = raw.strip_prefix('"').unwrap().strip_suffix('"').unwrap();
                assert!(fields.insert(name, value).is_none());
            }
            assert!((0..800).contains(&fields["x"].parse::<i32>().unwrap()));
            assert!((0..600).contains(&fields["y"].parse::<i32>().unwrap()));
            assert_eq!(fields["font-family"], "monospace");
            assert!(fields["font-size"].parse::<u32>().unwrap() > 0);
            let color = fields["fill"].strip_prefix('#').unwrap();
            assert_eq!(color.len(), 6);
            u32::from_str_radix(color, 16).unwrap();
            if fields.len() == 6 {
                assert_eq!(fields["font-weight"], "bold");
            } else {
                assert_eq!(fields.len(), 5);
            }
            labels.push(label);
        } else {
            geometry.push_str(line);
            geometry.push('\n');
        }
    }
    let headings = [
        "BROADSWORD GIS TOPO: ",
        "N",
        "GRID: ",
        "MIN: ",
        "MAX: ",
        "SLOPE: ",
        "UTM: ",
        "E:",
        "N:",
        "WGS84: ",
        "ENGINE: gis-core",
        "SCALE 0 ",
    ];
    assert_eq!(labels.len(), headings.len());
    for (label, prefix) in labels.iter().zip(headings) {
        assert!(label.starts_with(prefix), "{label}");
    }
    let elevation = |text: &str| {
        text.split_once(": ")
            .unwrap()
            .1
            .strip_suffix(" m")
            .unwrap()
            .parse::<f64>()
            .unwrap()
    };
    assert!(elevation(labels[3]) < elevation(labels[4]));
    assert_eq!(geometry.matches("fill=\"rgb(").count(), 32 * 32);
    assert!(geometry.matches("<line ").count() > 1);
    let scene = vector2d::svg::parse_svg(&geometry).expect("parse exported contour geometry");
    assert_eq!((scene.width, scene.height), (800, 600));
    assert!(!scene.commands.is_empty());
    assert!(svg.contains(&format!("BROADSWORD GIS TOPO: {preset} [")));
    assert!(svg.contains("GRID: 33x33"));
    assert!(svg.contains("UTM: Z10N"));
    let uri = format!("geo://maps/{preset}.svg");
    let db = &app.workspace.context.doc.db;
    let map = db.get_by_uri(&uri).unwrap();
    assert_eq!(map.payload.as_slice(), svg.as_bytes());
    assert_eq!(map.metadata["grid"], "33x33");
    assert_eq!(map.metadata["utm_zone"], "10");
    let level = db
        .get_by_uri(&format!("geo://levels/{preset}.bslevel"))
        .unwrap();
    let decoded = PlayableLevel::from_text(std::str::from_utf8(&level.payload).unwrap()).unwrap();
    assert_eq!(decoded.name, preset);
    let grid = decoded.heightfield.unwrap();
    assert_eq!((grid.ncols, grid.nrows), (33, 33));
    assert_eq!(app.workspace.interactive.geo.last_svg_bytes, svg.len());
    assert_eq!(app.workspace.interactive.geo.last_dem_dims, (33, 33));
    assert_eq!(app.workspace.interactive.geo.loaded_dem_name, preset);
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some(uri.as_str())
    );
    assert!(
        app.mode_status.contains(&format!("preset {preset}")),
        "{}",
        app.mode_status
    );
}

#[test]
fn failed_first_map_preserves_the_document_and_outer_transaction() {
    let folder = Folder::new();
    let mut app = App::new_cpu_preview();
    let doc = &mut app.workspace.context.doc;
    let part = doc
        .publish_cad_part(
            "neighbor",
            [0.2, 0.1, 0.01],
            MaterialSpec::aluminum_6061(),
            8,
            12,
        )
        .unwrap();
    doc.begin_transaction();
    fail_after_encoding(&mut app, &folder);
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
    assert!(app.workspace.context.doc.in_transaction());
    let (path, text) = app
        .export_geo_svg_to_path(&folder.0.join("map.svg"))
        .unwrap();
    assert_eq!(text, fs::read_to_string(&path).unwrap());
    verify_file(&app, &path, "alpine_ridge");
    assert_eq!(
        app.workspace.context.doc.verified_part("neighbor").unwrap(),
        &part
    );
    app.workspace.context.doc.commit_transaction().unwrap();
    assert!(!app.workspace.context.doc.in_transaction());
}

#[test]
fn late_prompt_failure_keeps_prior_map_and_level_until_confirmed_retry() {
    let folder = Folder::new();
    let mut app = App::new_cpu_preview();
    let path = folder.0.join("chosen.svg");
    let (_, original) = app.export_geo_svg_to_path(&path).unwrap();
    let db = &app.workspace.context.doc.db;
    let map = db
        .get_by_uri("geo://maps/alpine_ridge.svg")
        .unwrap()
        .clone();
    let level = db
        .get_by_uri("geo://levels/alpine_ridge.bslevel")
        .unwrap()
        .clone();
    app.workspace.interactive.geo.seed = 987_654;
    app.workspace.interactive.geo.adjust_elevation(12.0);
    let prior = Prior::capture(&app);
    let long = folder.0.join(format!("{}.svg", "x".repeat(1024)));
    app.open_path_request(PathRequestKind::ExportGeoSvg, long.display().to_string());
    let err = app.submit_path_request().unwrap_err();
    assert!(err.contains("Failed to write"), "{err}");
    assert_eq!(app.path_requests.phase(), Some(&PathRequestPhase::Editing));
    assert_eq!(app.mode_status, err);
    prior.assert_preserved(&app);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);

    app.path_requests.set_text(path.display().to_string());
    assert!(matches!(
        app.submit_path_request().unwrap(),
        PathRequestOutcome::NeedsOverwriteConfirmation { .. }
    ));
    prior.assert_preserved(&app);
    assert_eq!(app.confirm_path_overwrite().unwrap(), path);
    verify_file(&app, &path, "alpine_ridge");
    assert_ne!(fs::read_to_string(&path).unwrap(), original);
    let db = &app.workspace.context.doc.db;
    for old in [map, level] {
        let current = db.get_by_uri(&old.uri).unwrap();
        assert_eq!(current.id, old.id);
        assert_eq!(current.version, old.version + 1);
        assert_ne!(current.payload, old.payload);
    }
}

#[test]
fn active_preset_map_and_remembered_import_survive_distinct_or_shared_level_names() {
    for same_name in [false, true] {
        let folder = Folder::new();
        let project = folder.0.join("terrain.bssession");
        let mut app = App::new_cpu_preview();
        app.save_project_as(&project).unwrap();
        app.workspace.interactive.geo.cycle_preset();
        let preset = app.workspace.interactive.geo.preset_name();
        assert_eq!(preset, "volcanic_caldera");
        let imported = if same_name { preset } else { "survey" };
        let dem = folder.0.join(format!("{imported}.tif"));
        let grid = DemGrid {
            ncols: 9,
            nrows: 7,
            xllcorner: 595_600.0,
            yllcorner: 5_181_050.0,
            cellsize: 30.0,
            nodata: -9999.0,
            data: (0..63).map(|i| 130.0 + f64::from(i) * 1.5).collect(),
        };
        GeoRaster::from_dem_grid(&grid, "EPSG:32610")
            .unwrap()
            .write_geotiff(&dem)
            .unwrap();
        // Use the real raster-to-game pipeline without requesting extra copies
        // of its print previews in the process-wide scratch directory.
        let (_, _, handoff, summary) = run_geo_real_pipeline(
            &GeoImportConfig::new(&dem, vec![]),
            &PrintMapOptions::default(),
            &mut app.workspace.context.doc,
        )
        .unwrap();
        app.apply_playable_level(&handoff.level).unwrap();
        assert!(app.sync_remembered_geo_terrain_doc().unwrap());
        assert_eq!(summary.dims, (9, 7));
        let remembered = app.remembered_geo_terrain().unwrap().unwrap();
        assert_eq!(remembered.name, imported);
        let prior = Prior::capture(&app);
        assert!(prior.terrain.heightfield.is_some());
        fail_after_encoding(&mut app, &folder);

        let path = folder.0.join("preset.svg");
        app.export_geo_svg_to_path(&path).unwrap();
        verify_file(&app, &path, preset);
        assert_eq!(
            app.mode_status
                .contains("Replaced the imported level record"),
            same_name
        );
        assert_eq!(app.export_playable_level("visible"), prior.terrain);
        assert_eq!(app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY), prior.import);
        let db = &app.workspace.context.doc.db;
        for uri in [
            summary.svg_uri.as_str(),
            summary.png_uri.as_str(),
            LAST_IMPORTED_TERRAIN_URI,
            LAST_IMPORTED_TERRAIN_GRID_URI,
        ] {
            let previous = prior.db.get_by_uri(uri).unwrap();
            assert_eq!(db.get_by_uri(uri), Some(previous));
        }
        let old_level = prior.db.get_by_uri(&summary.level_uri).unwrap();
        let current = db.get_by_uri(&summary.level_uri).unwrap();
        if same_name {
            assert_eq!(current.id, old_level.id);
            assert_eq!(current.version, old_level.version + 1);
            assert_ne!(current.payload, old_level.payload);
        } else {
            assert_eq!(current, old_level);
        }
        app.export_geo_svg_to_path(&path).unwrap();
        assert!(
            !app.mode_status
                .contains("Replaced the imported level record")
        );
        app.save_project().unwrap();
        let mut fresh = App::new_cpu_preview();
        fresh.open_project_checked(&project).unwrap();
        assert_eq!(fresh.remembered_geo_terrain().unwrap(), Some(remembered));
        let reply = fresh.run_geo_live_terrain("remembered", None).unwrap();
        assert!(
            reply.contains(&format!("source=imported;imported={imported}")),
            "{reply}"
        );
        assert!(reply.contains("cells=9x7"), "{reply}");
    }
}
