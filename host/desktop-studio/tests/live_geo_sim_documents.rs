//! W17-F: Geo and Sim run on their open documents.
//!
//! - Geo remembers the last imported terrain and uses it by default for
//!   `geo_live_terrain` (and `RunOnDocument`), falling back to the active
//!   Geo Studio preset with a clear status when no terrain was imported.
//! - Older projects without a remembered terrain record still open cleanly.
//! - `live_adapters::sim_case` and `DesktopStudioApp::run_sim_live_case` run
//!   the open Sim case/document (not a hardcoded preset) and produce results
//!   identical to the Sim Studio UI solve (`SimSolveAndPublish` / `SimCheckMesh`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use asset_db::AssetDb;
use desktop_studio::DesktopStudioApp;
use desktop_studio::geo_real_import::{
    GEO_IMPORTED_TERRAIN_DOC_KEY, GeoImportConfig, LAST_IMPORTED_TERRAIN_GRID_URI,
    LAST_IMPORTED_TERRAIN_URI, PrintMapOptions, run_geo_real_pipeline,
};
use desktop_studio::live_runs::sim_case::{
    SimCaseAdapterError, SimCaseSpec, extract_sim_case_spec, run_sim_case,
    sim_case_spec_from_project_doc,
};
use desktop_studio::modes_ui::ModeUiAction;
use desktop_studio::project_docs::sim_analysis;
use desktop_studio::studio_shell::StudioId;
use foundation::json::{JsonValue, parse_json};
use gis_core::DemGrid;
use gis_core::facade::GeoRaster;
use live_link::generate_synthetic_dem_ascii;

const UI_FEM_URI: &str = "sim://fem/beam_solution.json";
const TIMEOUT: Duration = Duration::from_secs(60);

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w17f_{label}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn project(&self, name: &str) -> PathBuf {
        let folder = self.0.join(name);
        fs::create_dir_all(&folder).expect("create project dir");
        folder.join(format!("{name}.bssession"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_dem(ncols: usize, nrows: usize, base_m: f64, scale_m: f64) -> DemGrid {
    let mut data = Vec::with_capacity(ncols * nrows);
    for r in 0..nrows {
        for c in 0..ncols {
            let u = c as f64 / (ncols.saturating_sub(1).max(1)) as f64;
            let v = r as f64 / (nrows.saturating_sub(1).max(1)) as f64;
            data.push(base_m + scale_m * (u * 0.7 + v * 0.3 + 0.25 * (u * v)));
        }
    }
    DemGrid {
        ncols,
        nrows,
        xllcorner: 595_600.0,
        yllcorner: 5_181_050.0,
        cellsize: 30.0,
        nodata: -9999.0,
        data,
    }
}

fn write_dem(path: &Path, grid: &DemGrid, crs: &str) {
    GeoRaster::from_dem_grid(grid, crs)
        .expect("build raster")
        .write_geotiff(path)
        .expect("write GeoTIFF");
}

const IMPORT_CACHE: [&str; 2] = [LAST_IMPORTED_TERRAIN_URI, LAST_IMPORTED_TERRAIN_GRID_URI];

fn saved_survey(project: &Path, scale: f64) -> DesktopStudioApp {
    let dem = project.with_file_name("survey.tif");
    write_dem(&dem, &make_dem(6, 5, 100.0, scale), "EPSG:32610");
    let mut app = DesktopStudioApp::new_cpu_preview();
    // Run the real import, keeping print previews out of global scratch.
    let (_, _, _, summary) = run_geo_real_pipeline(
        &GeoImportConfig::new(&dem, vec![]),
        &PrintMapOptions::default(),
        &mut app.workspace.context.doc,
    )
    .unwrap();
    app.workspace.focus_asset(summary.svg_uri, [0.0, 2.5, 8.0]);
    assert!(app.sync_remembered_geo_terrain_doc().unwrap());
    app.save_project_as(project).unwrap();
    for uri in IMPORT_CACHE {
        assert!(
            app.workspace.context.doc.db.get_by_uri(uri).is_some(),
            "{uri}"
        );
    }
    app
}

fn assert_retired_survey(app: &DesktopStudioApp) {
    for uri in IMPORT_CACHE {
        assert!(
            app.workspace.context.doc.db.get_by_uri(uri).is_none(),
            "{uri}"
        );
    }
}

#[test]
fn geo_direct_settings_import_retains_an_offline_survey_and_its_asset_links() {
    let dir = Scratch::new("geo_direct_settings");
    let mut app = saved_survey(&dir.project("survey"), 40.0);
    let before = app.remembered_geo_terrain().unwrap().unwrap();
    let saved = app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY).unwrap();
    fs::remove_file(&before.dem_path).unwrap();
    let map = app.workspace.context.selected_uri.clone().unwrap();
    let db = &mut app.workspace.context.doc.db;
    let map_id = db.get_by_uri(&map).unwrap().id;
    let grid = db
        .get_by_uri(LAST_IMPORTED_TERRAIN_GRID_URI)
        .unwrap()
        .clone();
    db.add_dependency(map_id, grid.id).unwrap();
    app.workspace
        .focus_asset(LAST_IMPORTED_TERRAIN_GRID_URI, [0., 2.5, 8.]);
    let mut settings = DesktopStudioApp::new_cpu_preview().capture_session();
    assert!(settings.is_settings_only() && settings.studio_docs().next().is_none());
    settings.audio_bpm = 157.;
    app.apply_session(&settings).unwrap();
    assert_eq!(app.capture_session().audio_bpm, 157.);
    assert_eq!(app.remembered_geo_terrain().unwrap(), Some(before));
    assert_eq!(app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY), Some(saved));
    let db = &app.workspace.context.doc.db;
    assert_eq!(db.get_by_uri(&grid.uri), Some(&grid));
    assert!(db.dependencies(map_id).contains(&grid.id));
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some(LAST_IMPORTED_TERRAIN_GRID_URI)
    );
    let reply = app.run_geo_live_terrain("retained", None).unwrap();
    assert!(reply.contains("relief_m=50.000"), "{reply}");
}

#[test]
fn geo_named_legacy_session_cannot_adopt_the_current_projects_survey() {
    let dir = Scratch::new("geo_named_settings");
    let mut app = saved_survey(&dir.project("survey"), 40.0);
    let path = dir.project("legacy");
    fs::write(&path, "BSSESSION 1\nstudio=0\naudio_bpm=152\n").unwrap();
    let installed = app.load_session_from_path(&path).unwrap();
    assert!(installed.is_settings_only());
    assert_eq!(app.capture_session().audio_bpm, 152.);
    assert_retired_survey(&app);
    assert_eq!(app.remembered_geo_terrain().unwrap(), None);
    assert_eq!(app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY), None);
}

#[test]
fn geo_project_replacement_preserves_a_retained_maps_inputs_until_detached() {
    let dir = Scratch::new("geo_replace_dependency");
    let mut app = saved_survey(&dir.project("survey"), 40.0);
    let selection = app.workspace.context.selected_uri.clone().unwrap();
    let original = app.project_path();
    let db = &mut app.workspace.context.doc.db;
    let map = db.get_by_uri(&selection).unwrap().id;
    let caches = IMPORT_CACHE.map(|uri| db.get_by_uri(uri).unwrap().clone());
    let target = dir.project("target");
    let mut incoming = DesktopStudioApp::new_cpu_preview();
    incoming.workspace.interactive.sim.load_kn = 49.;
    incoming.save_project_as(&target).unwrap();
    let load = app.workspace.interactive.sim.load_kn;
    assert_ne!(load, 49.);
    let doc = app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY).unwrap();
    for record in &caches {
        app.workspace
            .context
            .doc
            .db
            .add_dependency(map, record.id)
            .unwrap();
        let reason = app.load_session_from_path(&target).unwrap_err();
        assert!(reason.contains(&selection), "{reason}");
        assert_eq!(app.project_path(), original);
        assert_eq!(app.workspace.interactive.sim.load_kn, load);
        assert_eq!(
            app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY).as_ref(),
            Some(&doc)
        );
        let db = &mut app.workspace.context.doc.db;
        for cached in &caches {
            assert_eq!(db.get_by_uri(&cached.uri), Some(cached));
        }
        assert!(db.dependencies(map).contains(&record.id));
        assert!(db.remove_dependency(map, record.id));
    }
    app.load_session_from_path(&target).unwrap();
    assert_retired_survey(&app);
    assert_eq!(app.workspace.interactive.sim.load_kn, 49.);
    assert_eq!(app.remembered_geo_terrain().unwrap(), None);
}

#[test]
fn geo_replacement_rejects_discarding_recorded_terrain_provenance() {
    let dir = Scratch::new("geo_replace_provenance");
    let mut app = saved_survey(&dir.project("survey"), 40.0);
    let db = &mut app.workspace.context.doc.db;
    let grid = db
        .get_by_uri(LAST_IMPORTED_TERRAIN_GRID_URI)
        .unwrap()
        .clone();
    let origin =
        asset_db::ProvenanceRecord::new("survey", "1", "grid", Vec::new(), Default::default());
    db.set_provenance(grid.id, origin.clone()).unwrap();
    // Check replacement both with an authored document and with a blank
    // project whose serialized header is identical to legacy settings.
    let mut other = DesktopStudioApp::new_cpu_preview();
    other.workspace.interactive.sim.load_kn = 49.;
    let incoming = other.capture_project().unwrap();
    assert!(incoming.studio_docs().next().is_some());
    let prior_load = app.workspace.interactive.sim.load_kn;
    assert_ne!(prior_load, 49.);
    let error = app.apply_session(&incoming).unwrap_err();
    assert!(
        error.contains("provenance") && error.contains(&grid.uri),
        "{error}"
    );
    let db = &app.workspace.context.doc.db;
    assert_eq!(db.get_by_uri(&grid.uri), Some(&grid));
    assert_eq!(db.provenance(grid.id), Some(&origin));
    assert_eq!(app.workspace.interactive.sim.load_kn, prior_load);

    let blank = DesktopStudioApp::new_cpu_preview();
    let settings = blank.capture_session();
    assert!(settings.is_settings_only() && settings.studio_docs().next().is_none());
    let project = blank.capture_project().unwrap();
    assert_eq!(project.to_text(), settings.to_text());
    let path = dir.project("blank");
    project.save_to_path(&path).unwrap();
    let named = desktop_studio::StudioSessionData::load_from_path(&path).unwrap();
    assert_eq!(project, settings);
    assert_eq!(settings, named);
    let mut edited = named.clone();
    edited.audio_gain[2] = edited.audio_gain[2].next_up();
    assert_ne!(edited, settings);
    let mut with_doc = settings.clone();
    with_doc.set_studio_doc("notes", "terrain".into()).unwrap();
    assert_ne!(with_doc, project);
    for replacement in [&project, &named] {
        let error = app.apply_session(replacement).unwrap_err();
        assert!(
            error.contains("provenance") && error.contains(&grid.uri),
            "{error}"
        );
        let db = &app.workspace.context.doc.db;
        assert_eq!(db.get_by_uri(&grid.uri), Some(&grid));
        assert_eq!(db.provenance(grid.id), Some(&origin));
    }
    app.apply_session(&settings).unwrap();
    let legacy = desktop_studio::StudioSessionData::from_text(&settings.to_text()).unwrap();
    app.apply_session(&legacy).unwrap();
    let db = &app.workspace.context.doc.db;
    assert_eq!(db.get_by_uri(&grid.uri), Some(&grid));
    assert_eq!(db.provenance(grid.id), Some(&origin));
}

#[test]
fn geo_session_loading_a_project_without_terrain_cannot_republish_the_previous_import() {
    let dir = Scratch::new("geo_session_empty");
    let mut app = saved_survey(&dir.project("first"), 40.0);
    let selection = app.workspace.context.selected_uri.clone().unwrap();
    let map = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(&selection)
        .unwrap()
        .clone();
    let empty = dir.project("empty");
    DesktopStudioApp::new_cpu_preview()
        .save_project_as(&empty)
        .unwrap();
    app.load_session_from_path(&empty).unwrap();
    assert_eq!(app.remembered_geo_terrain().unwrap(), None);
    assert_retired_survey(&app);
    assert_eq!(
        app.workspace.context.doc.db.get_by_uri(&selection),
        Some(&map)
    );
    assert_eq!(app.workspace.context.selected_uri, Some(selection));
    let reply = app.run_geo_live_terrain("fresh", None).unwrap();
    assert!(reply.contains("source=preset"), "{reply}");
    assert_eq!(app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY), None);
    app.save_project().unwrap();
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.load_session_from_path(&empty).unwrap();
    assert_eq!(reopened.remembered_geo_terrain().unwrap(), None);
}

#[test]
fn geo_session_script_load_resolves_the_incoming_project_even_with_equal_names() {
    let dir = Scratch::new("geo_session_script");
    let mut app = saved_survey(&dir.project("first"), 40.0);
    let second = dir.project("second");
    let other = saved_survey(&second, 180.0);
    let expected = other.remembered_geo_terrain().unwrap().unwrap();
    let document = other.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY).unwrap();
    app.run_script_text(&format!("load_session \"{}\"", second.display()))
        .unwrap();
    assert_eq!(app.remembered_geo_terrain().unwrap(), Some(expected));
    assert_retired_survey(&app);
    let reply = app.run_geo_live_terrain("second", None).unwrap();
    assert!(reply.contains("source=imported;imported=survey"), "{reply}");
    assert!(reply.contains("relief_m=225.000"), "{reply}");
    assert_eq!(
        app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY),
        Some(document)
    );
}

#[test]
fn geo_session_f7_reloads_new_elevations_even_when_saved_metadata_matches_exactly() {
    let dir = Scratch::new("geo_session_f7");
    let project = dir.project("first");
    let mut app = saved_survey(&project, 40.0);
    let before = app.remembered_geo_terrain().unwrap().unwrap();
    fs::remove_file(&before.dem_path).unwrap();
    write_dem(
        &before.dem_path,
        &make_dem(6, 5, 100.0, 180.0),
        "EPSG:32610",
    );
    app.handle_event(desktop_studio::win32_host::HostEvent::QuickLoadSession)
        .unwrap();
    assert_eq!(app.remembered_geo_terrain().unwrap(), Some(before));
    let reply = app.run_geo_live_terrain("reloaded", None).unwrap();
    assert!(reply.contains("relief_m=225.000"), "{reply}");
    assert_retired_survey(&app);
}

#[test]
fn geo_session_failed_install_preserves_offline_grid_until_successful_direct_apply() {
    let dir = Scratch::new("geo_session_failure");
    let mut app = saved_survey(&dir.project("first"), 40.0);
    let before = app.remembered_geo_terrain().unwrap().unwrap();
    let records = IMPORT_CACHE.map(|uri| {
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(uri)
            .unwrap()
            .clone()
    });
    fs::remove_file(&before.dem_path).unwrap();
    app.workspace
        .focus_asset(LAST_IMPORTED_TERRAIN_GRID_URI, [0.0, 2.5, 8.0]);
    let incoming = DesktopStudioApp::new_cpu_preview()
        .capture_project()
        .unwrap();
    let mut damaged = incoming.clone();
    damaged
        .set_studio_doc(
            desktop_studio::project_docs::artifact_index::DOC_KEY,
            "{}".into(),
        )
        .unwrap();
    let error = app.apply_session(&damaged).unwrap_err();
    assert!(error.contains("artifact_index"), "{error}");
    assert_eq!(
        app.workspace.context.selected_uri.as_deref(),
        Some(LAST_IMPORTED_TERRAIN_GRID_URI)
    );
    app.save_project().unwrap();
    for record in &records {
        assert_eq!(
            app.workspace.context.doc.db.get_by_uri(&record.uri),
            Some(record)
        );
    }
    assert_eq!(app.remembered_geo_terrain().unwrap(), Some(before));
    let reply = app.run_geo_live_terrain("offline", None).unwrap();
    assert!(reply.contains("source=imported;imported=survey"), "{reply}");
    assert!(reply.contains("relief_m=50.000"), "{reply}");
    app.apply_session(&incoming).unwrap();
    assert_retired_survey(&app);
    assert!(app.workspace.context.selected_uri.is_none());
    assert_eq!(app.remembered_geo_terrain().unwrap(), None);
}

fn rainier_tif() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../domains/geo/gis-core/test_data/mt_rainier_patch_utm10n.tif")
}

fn script_reply(app: &mut DesktopStudioApp, line: &str, key: &str) -> String {
    let out = app
        .run_script_text(line)
        .unwrap_or_else(|e| panic!("{line}: {e}"));
    out.queries
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .unwrap_or_else(|| panic!("missing reply for '{key}' in '{line}'"))
}

fn ui_fem_json(app: &DesktopStudioApp) -> String {
    let rec = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(UI_FEM_URI)
        .expect("UI FEM beam_solution.json");
    String::from_utf8(rec.payload.to_vec()).expect("UTF-8 UI FEM JSON")
}

/// Strips only session-local AssetDb/part revision counters so live-run and UI
/// `beam_solution.json` reports can be compared on every physical, geometric,
/// material, equilibrium, stress, deflection, frequency, and refinement field.
fn strip_session_revisions(json_text: &str) -> JsonValue {
    let JsonValue::Object(mut obj) = parse_json(json_text).expect("valid beam_solution.json")
    else {
        panic!("expected JSON object");
    };
    for key in [
        "geometry_revision",
        "part_revision",
        "source_asset",
        "source_version",
        "source_sha256",
        "source_manifest_sha256",
    ] {
        obj.remove(key);
    }
    JsonValue::Object(obj)
}

#[test]
fn geo_remembers_last_imported_terrain_and_uses_it_by_default() {
    let dir = Scratch::new("geo_remember");
    let project = dir.project("geo_demo");
    let dem_a = dir.path("ridge_a.tif");
    let dem_b = dir.path("basin_b.tif");
    write_dem(&dem_a, &make_dem(6, 5, 100.0, 40.0), "EPSG:32610");
    write_dem(&dem_b, &make_dem(9, 7, 450.0, 180.0), "EPSG:32610");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&project).expect("save project");
    assert!(!app.has_imported_geo_terrain());
    assert_eq!(app.remembered_geo_terrain().expect("remembered"), None);

    // Import DEM A and verify `geo_live_terrain` without a path uses it by default.
    app.import_dem_from_path(&dem_a).expect("import DEM A");
    assert!(app.has_imported_geo_terrain());
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(LAST_IMPORTED_TERRAIN_URI)
            .is_some()
    );
    let remembered_a = app
        .remembered_geo_terrain()
        .expect("read remembered A")
        .expect("remembered A present");
    assert_eq!(remembered_a.name, "ridge_a");
    assert_eq!(remembered_a.dims, (6, 5));
    assert_eq!(remembered_a.adapter_error, None);

    let default_a = script_reply(&mut app, "geo_live_terrain live_a", "geo_live_terrain");
    assert!(default_a.contains("cells=6x5"), "{default_a}");
    assert!(default_a.contains("relief_m=50.000"), "{default_a}");
    assert!(
        default_a.contains("source=imported;imported=ridge_a"),
        "{default_a}"
    );
    assert!(
        app.mode_status.contains("imported ridge_a"),
        "{}",
        app.mode_status
    );

    // Explicit path run on DEM A produces identical terrain geometry stats.
    let explicit_a = script_reply(
        &mut app,
        &format!("geo_live_terrain explicit_a \"{}\"", dem_a.display()),
        "geo_live_terrain",
    );
    assert!(explicit_a.contains("cells=6x5"), "{explicit_a}");
    assert!(explicit_a.contains("relief_m=50.000"), "{explicit_a}");

    // Import DEM B: the LAST imported terrain replaces A.
    app.import_dem_from_path(&dem_b).expect("import DEM B");
    let remembered_b = app
        .remembered_geo_terrain()
        .expect("read remembered B")
        .expect("remembered B present");
    assert_eq!(remembered_b.name, "basin_b");
    assert_eq!(remembered_b.dims, (9, 7));

    // A failed import must not clobber the last good imported terrain.
    let corrupt = dir.path("corrupt.tif");
    fs::write(&corrupt, b"not a tif").expect("write corrupt");
    assert!(app.import_dem_from_path(&corrupt).is_err());
    assert_eq!(
        app.remembered_geo_terrain()
            .expect("read remembered after failure")
            .map(|r| r.name),
        Some("basin_b".to_owned())
    );

    // Explicit one-off run on DEM A must not clobber the remembered terrain (DEM B).
    let override_a = script_reply(
        &mut app,
        &format!("geo_live_terrain override_a \"{}\"", dem_a.display()),
        "geo_live_terrain",
    );
    assert!(override_a.contains("cells=6x5"), "{override_a}");

    let default_b = script_reply(&mut app, "geo_live_terrain live_b", "geo_live_terrain");
    assert!(default_b.contains("cells=9x7"), "{default_b}");
    assert!(default_b.contains("relief_m=225.000"), "{default_b}");
    assert!(
        default_b.contains("source=imported;imported=basin_b"),
        "{default_b}"
    );
    assert!(
        app.mode_status.contains("imported basin_b"),
        "{}",
        app.mode_status
    );
    assert!(app.check_project_artifacts().expect("check").is_clean());

    // Save and reopen: the reopened project still remembers DEM B and runs on it by default.
    app.save_project()
        .expect("save project with remembered DEM");
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    let report = reopened.open_project_checked(&project).expect("reopen");
    assert!(report.is_clean(), "{report}");
    assert!(reopened.has_imported_geo_terrain());
    assert_eq!(
        reopened
            .remembered_geo_terrain()
            .expect("reopened remembered")
            .map(|r| r.name),
        Some("basin_b".to_owned())
    );
    let reopened_run = script_reply(
        &mut reopened,
        "geo_live_terrain live_b_reopened",
        "geo_live_terrain",
    );
    assert!(reopened_run.contains("cells=9x7"), "{reopened_run}");
    assert!(reopened_run.contains("relief_m=225.000"), "{reopened_run}");
    assert!(
        reopened_run.contains("source=imported;imported=basin_b"),
        "{reopened_run}"
    );

    // If the DEM file on disk is later removed, opening the project still succeeds,
    // and running `geo_live_terrain` fails closed with a clear error (never silently
    // substituting a preset).
    fs::remove_file(&dem_b).expect("delete DEM B");
    let mut missing_dem_app = DesktopStudioApp::new_cpu_preview();
    missing_dem_app
        .open_project(&project)
        .expect("project with missing DEM still opens");
    assert!(missing_dem_app.has_imported_geo_terrain());
    let err = missing_dem_app
        .run_script_text("geo_live_terrain after_delete")
        .expect_err("missing remembered DEM must fail closed");
    assert!(err.contains("basin_b"), "{err}");
}

#[test]
fn geo_run_on_document_starts_immediately_after_import_and_runs_imported_dem() {
    let dir = Scratch::new("geo_run_button");
    let project = dir.project("geo_ui");
    let dem = dir.path("alpine_site.tif");
    write_dem(&dem, &make_dem(8, 6, 300.0, 120.0), "EPSG:32610");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Geo);
    app.save_project_as(&project).expect("save project");
    app.import_dem_from_path(&dem).expect("import DEM");

    app.execute_mode_ui_action(ModeUiAction::RunOnDocument)
        .expect("RunOnDocument in Geo after import");
    assert!(
        !app.command_palette.is_open(),
        "RunOnDocument must not prompt for a path once a terrain was imported"
    );
    assert!(
        app.mode_status.starts_with("Started live run geo/terrain"),
        "{}",
        app.mode_status
    );

    let deadline = Instant::now() + TIMEOUT;
    while app.artifact_index().expect("index").len() < 4 {
        app.step_and_render().expect("render");
        assert!(
            Instant::now() < deadline,
            "geo/terrain live run did not publish: {}",
            app.mode_status
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        app.mode_status.contains("imported alpine_site") && app.mode_status.contains("8x6 cells"),
        "{}",
        app.mode_status
    );
    assert!(app.check_project_artifacts().expect("check").is_clean());
}

#[test]
fn geo_real_fixture_is_remembered_and_incompatible_dems_fail_closed() {
    let dir = Scratch::new("geo_real_and_fail");
    let project = dir.project("geo_real");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&project).expect("save project");

    // 1. Real Mt. Rainier UTM10N fixture is remembered and runs directly on `geo_live_terrain`.
    let mut cfg = GeoImportConfig::new(rainier_tif(), Vec::new());
    cfg.name = "mt_rainier_patch".to_owned();
    let summary = app
        .import_real_geo_and_export_map(&cfg)
        .expect("import real Rainier");
    let reply = script_reply(
        &mut app,
        "geo_live_terrain rainier_live",
        "geo_live_terrain",
    );
    assert!(
        reply.contains(&format!("cells={}x{}", summary.dims.0, summary.dims.1)),
        "{reply}"
    );
    assert!(
        reply.contains("source=imported;imported=mt_rainier_patch"),
        "{reply}"
    );

    // 2. Warping Mt. Rainier into EPSG:3857 introduces rotated NODATA corner cells;
    // the remembered terrain records that incompatibility and `geo_live_terrain`
    // fails closed rather than falling back to a preset or the earlier UTM raster.
    let mut warped_cfg = GeoImportConfig::new(rainier_tif(), Vec::new());
    warped_cfg.name = "rainier_3857".to_owned();
    warped_cfg.target_crs = Some("EPSG:3857".to_owned());
    app.import_real_geo_and_export_map(&warped_cfg)
        .expect("import warped Rainier");
    let warped_remembered = app
        .remembered_geo_terrain()
        .expect("remembered warped")
        .expect("warped remembered present");
    assert_eq!(warped_remembered.name, "rainier_3857");
    assert!(warped_remembered.adapter_error.is_some());
    let before_warped_artifacts = app.artifact_index().expect("index").len();
    let warped_err = app
        .run_script_text("geo_live_terrain warped_live")
        .expect_err("warped DEM with NODATA corners must fail closed");
    assert!(warped_err.contains("NODATA"), "{warped_err}");
    assert_eq!(
        app.artifact_index().expect("index").len(),
        before_warped_artifacts
    );

    // 3. Geographic (EPSG:4326) DEM can be imported into Geo Studio, but cannot be
    // carried unchanged by geo_terrain_bridge: live run fails closed instead of
    // substituting a preset or an earlier terrain.
    let wgs84_path = dir.path("wgs84_patch.tif");
    let wgs84 = DemGrid {
        ncols: 5,
        nrows: 4,
        xllcorner: -121.8,
        yllcorner: 46.7,
        cellsize: 0.002,
        nodata: -9999.0,
        data: (0..20).map(|i| 500.0 + f64::from(i) * 5.0).collect(),
    };
    write_dem(&wgs84_path, &wgs84, "EPSG:4326");
    app.import_dem_from_path(&wgs84_path)
        .expect("import EPSG:4326 DEM");
    let remembered = app
        .remembered_geo_terrain()
        .expect("remembered")
        .expect("wgs84 remembered");
    assert!(remembered.adapter_error.is_some());

    let before_artifacts = app.artifact_index().expect("index").len();
    let err = app
        .run_script_text("geo_live_terrain wgs84_live")
        .expect_err("geographic imported DEM must fail closed");
    assert!(err.contains("geographic"), "{err}");
    assert_eq!(app.artifact_index().expect("index").len(), before_artifacts);
}

#[test]
fn geo_without_imported_terrain_uses_preset_with_clear_status_and_older_projects_open() {
    let dir = Scratch::new("geo_preset_legacy");
    let project = dir.project("legacy_geo");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Geo);
    app.save_project_as(&project).expect("save project");
    assert!(!app.has_imported_geo_terrain());

    // Without an imported terrain, RunOnDocument still asks for arguments as before.
    app.execute_mode_ui_action(ModeUiAction::RunOnDocument)
        .expect("RunOnDocument with no imported terrain");
    assert_eq!(
        app.command_palette.argument_entry(),
        Some(("geo_live_terrain", "terrain "))
    );
    app.command_palette.close();

    // Running `geo_live_terrain <name>` with no imported terrain uses the active preset
    // and reports a clear status.
    let alpine_reply = script_reply(&mut app, "geo_live_terrain preset_a", "geo_live_terrain");
    assert!(alpine_reply.contains("cells=33x33"), "{alpine_reply}");
    assert!(
        alpine_reply.contains("source=preset;preset=alpine_ridge"),
        "{alpine_reply}"
    );
    assert!(
        app.mode_status.contains("preset alpine_ridge")
            && app.mode_status.contains("no imported terrain"),
        "{}",
        app.mode_status
    );

    // Switching Geo preset updates the preset live run output.
    app.workspace.interactive.geo.cycle_preset(); // volcanic_caldera
    let caldera_reply = script_reply(&mut app, "geo_live_terrain preset_b", "geo_live_terrain");
    assert!(caldera_reply.contains("cells=33x33"), "{caldera_reply}");
    assert!(
        caldera_reply.contains("source=preset;preset=volcanic_caldera"),
        "{caldera_reply}"
    );
    assert!(
        app.mode_status.contains("preset volcanic_caldera")
            && app.mode_status.contains("no imported terrain"),
        "{}",
        app.mode_status
    );
    assert_ne!(
        alpine_reply.split("relief_m=").nth(1).map(|s| &s[..6]),
        caldera_reply.split("relief_m=").nth(1).map(|s| &s[..6]),
        "switching Geo preset must change terrain relief"
    );

    // Save an older-style project with no `geo_imported_terrain` doc and verify it opens cleanly.
    let legacy_project = dir.project("older_project");
    let mut legacy = DesktopStudioApp::new_cpu_preview();
    legacy.workspace.interactive.geo.cycle_preset();
    legacy.workspace.interactive.sim.cycle_preset();
    legacy.workspace.interactive.sim.adjust_load(6.0);
    legacy
        .save_project_as(&legacy_project)
        .expect("save legacy project");
    let saved_text = fs::read_to_string(&legacy_project).expect("read legacy file");
    assert!(
        !saved_text.contains("geo_imported_terrain"),
        "older project without imported terrain must not write geo_imported_terrain"
    );

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    let report = reopened
        .open_project_checked(&legacy_project)
        .expect("open older project");
    assert!(report.is_clean(), "{report}");
    assert!(!reopened.has_imported_geo_terrain());
    let reopened_reply = script_reply(
        &mut reopened,
        "geo_live_terrain from_legacy",
        "geo_live_terrain",
    );
    assert!(
        reopened_reply.contains("source=preset;preset=volcanic_caldera"),
        "{reopened_reply}"
    );
    assert!(
        reopened.mode_status.contains("no imported terrain"),
        "{}",
        reopened.mode_status
    );
}

#[test]
fn sim_case_adapter_and_live_run_equal_ui_solve_across_all_cases() {
    type SimCaseSetup = fn(&mut DesktopStudioApp);
    let cases: &[(&str, SimCaseSetup)] = &[
        ("cantilever_default", |_app| {}),
        ("simply_supported_edited", |app| {
            app.select_studio(StudioId::SimAnalysis);
            for action in [
                ModeUiAction::SimCyclePreset,
                ModeUiAction::SimAdjustLoad(8.0),
                ModeUiAction::SimAdjustStiffness(-40.0),
            ] {
                app.execute_mode_ui_action(action).expect("sim edit");
            }
        }),
        ("supported_strip_custom_len", |app| {
            app.select_studio(StudioId::SimAnalysis);
            app.execute_mode_ui_action(ModeUiAction::SimCyclePreset)
                .expect("simply supported");
            app.execute_mode_ui_action(ModeUiAction::SimToggleFootprint)
                .expect("supported strip");
            app.execute_mode_ui_action(ModeUiAction::SimAdjustLoad(15.0))
                .expect("load");
            app.workspace.interactive.sim.length_m = 3.2;
            app.workspace.interactive.sim.solve_fem();
        }),
        ("combined_cantilever", |app| {
            app.select_studio(StudioId::SimAnalysis);
            app.execute_mode_ui_action(ModeUiAction::SimCyclePreset)
                .expect("case 1");
            app.execute_mode_ui_action(ModeUiAction::SimCyclePreset)
                .expect("case 2");
            app.execute_mode_ui_action(ModeUiAction::SimAdjustLoad(-4.0))
                .expect("load");
            app.execute_mode_ui_action(ModeUiAction::SimAdjustStiffness(50.0))
                .expect("stiffness");
        }),
    ];

    let mut seen_solutions = Vec::new();
    for &(label, configure) in cases {
        let dir = Scratch::new(label);
        let project = dir.project(label);

        let mut ui = DesktopStudioApp::new_cpu_preview();
        configure(&mut ui);
        ui.select_studio(StudioId::SimAnalysis);
        ui.execute_mode_ui_action(ModeUiAction::SimSolveAndPublish)
            .expect("UI SimSolveAndPublish");
        let expected_json = ui_fem_json(&ui);

        let mut live = DesktopStudioApp::new_cpu_preview();
        configure(&mut live);
        live.save_project_as(&project).expect("save project");

        // 1. Direct adapter test (`live_adapters::sim_case`).
        let spec = extract_sim_case_spec(label, &live.workspace.interactive.sim, false)
            .expect("extract sim case spec");
        let mut db = AssetDb::new();
        let report = run_sim_case(&spec, &dir.path("adapter_out"), &mut db).expect("run_sim_case");

        assert_eq!(
            strip_session_revisions(&report.beam_solution_json),
            strip_session_revisions(&expected_json),
            "{label}"
        );
        assert_eq!(
            report.max_deflection_mm.to_bits(),
            ui.workspace.interactive.sim.max_deflection_mm.to_bits(),
            "{label}: max_deflection_mm"
        );
        assert_eq!(
            report.max_stress_mpa.to_bits(),
            ui.workspace.interactive.sim.max_stress_mpa.to_bits(),
            "{label}: max_stress_mpa"
        );
        assert_eq!(
            report.solution.safety_factor, ui.workspace.interactive.sim.safety_factor,
            "{label}: safety_factor"
        );
        assert_eq!(
            report.solution.natural_freq_hz, ui.workspace.interactive.sim.natural_freq_hz,
            "{label}: natural_freq_hz"
        );
        assert_eq!(
            report.profile_y, ui.workspace.interactive.sim.profile_y,
            "{label}: profile_y"
        );
        assert_eq!(
            report.relative_stress, ui.workspace.interactive.sim.relative_stress,
            "{label}: relative_stress"
        );
        assert_eq!(
            report.solver_label, ui.workspace.interactive.sim.solver_label,
            "{label}: solver_label"
        );
        assert_eq!(
            fs::read_to_string(&report.beam_solution.path).expect("read beam_solution.json"),
            report.beam_solution_json,
            "{label}: disk beam_solution.json"
        );
        assert_eq!(
            db.dependencies(report.manifest.asset_id),
            [report.beam_solution.asset_id, report.profile_csv.asset_id]
        );

        // 2. Full DesktopStudioApp live run pipeline (`run_sim_live_case`).
        let reply = live
            .run_sim_live_case(label, false)
            .expect("run_sim_live_case");
        assert!(
            reply.contains(&format!("case={}", spec.case_name())),
            "{reply}"
        );
        assert!(reply.contains("files=3;dir="), "{reply}");
        assert!(
            live.mode_status.starts_with(&format!("Live Sim {label}: ")),
            "{}",
            live.mode_status
        );
        let published_uri = format!("sim://live_case/{label}/beam_solution.json");
        let published = live
            .workspace
            .context
            .doc
            .db
            .get_by_uri(&published_uri)
            .expect("published live beam_solution.json");
        let published_json = String::from_utf8(published.payload.to_vec()).expect("UTF-8");
        assert_eq!(
            published_json, report.beam_solution_json,
            "{label}: AssetDb live beam_solution.json must be deterministic"
        );
        assert_eq!(
            strip_session_revisions(&published_json),
            strip_session_revisions(&expected_json),
            "{label}: AssetDb live beam_solution.json must equal UI solve"
        );
        let on_disk = project.parent().unwrap().join(format!(
            "{label}_artifacts/live/sim/{label}/beam_solution.json"
        ));
        assert_eq!(
            fs::read_to_string(&on_disk).expect("read published file"),
            report.beam_solution_json,
            "{label}: published file must match live solve"
        );
        assert!(live.check_project_artifacts().expect("check").is_clean());

        seen_solutions.push(strip_session_revisions(&expected_json));
    }

    // Confirm every case produced a distinct solution (proving no hardcoded preset was used).
    for i in 0..seen_solutions.len() {
        for j in (i + 1)..seen_solutions.len() {
            assert_ne!(
                seen_solutions[i], seen_solutions[j],
                "cases {i} and {j} must not collapse to the same preset solution"
            );
        }
    }
}

#[test]
fn sim_case_check_mesh_and_project_doc_roundtrip_match_ui_solve() {
    let dir = Scratch::new("sim_mesh_doc");
    let project = dir.project("sim_doc");

    let mut ui = DesktopStudioApp::new_cpu_preview();
    ui.select_studio(StudioId::SimAnalysis);
    ui.execute_mode_ui_action(ModeUiAction::SimCyclePreset)
        .expect("simply supported");
    ui.execute_mode_ui_action(ModeUiAction::SimToggleFootprint)
        .expect("supported strip");
    ui.execute_mode_ui_action(ModeUiAction::SimAdjustLoad(10.0))
        .expect("load");
    ui.save_project_as(&project).expect("save project");

    // Capture the persisted `sim_analysis` document payload directly and run the adapter from it.
    let doc_payload = sim_analysis::capture(&ui)
        .expect("capture sim_analysis")
        .expect("non-default sim_analysis doc");
    let doc_spec = sim_case_spec_from_project_doc("from_doc", &doc_payload, true)
        .expect("spec from project doc");

    // Run UI 2x mesh check for comparison.
    ui.execute_mode_ui_action(ModeUiAction::SimCheckMesh)
        .expect("UI SimCheckMesh");
    let expected_checked_json = ui_fem_json(&ui);

    let mut db = AssetDb::new();
    let doc_report =
        run_sim_case(&doc_spec, &dir.path("doc_out"), &mut db).expect("run_sim_case check_mesh");
    assert_eq!(
        strip_session_revisions(&doc_report.beam_solution_json),
        strip_session_revisions(&expected_checked_json)
    );
    assert!(doc_report.solution.refinement.is_some());

    // Reopen the saved project and run `run_sim_live_case(..., true)` on the restored Sim document.
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.open_project(&project).expect("reopen project");
    let reply = reopened
        .run_sim_live_case("reopened_mesh", true)
        .expect("run_sim_live_case check_mesh");
    assert!(reply.contains("check_mesh=true"), "{reply}");
    assert!(reply.contains("case=SUPPORTED_STRIP"), "{reply}");
    let rec = reopened
        .workspace
        .context
        .doc
        .db
        .get_by_uri("sim://live_case/reopened_mesh/beam_solution.json")
        .expect("reopened beam_solution.json");
    let reopened_json = String::from_utf8(rec.payload.to_vec()).expect("UTF-8");
    assert_eq!(reopened_json, doc_report.beam_solution_json);
    assert_eq!(
        strip_session_revisions(&reopened_json),
        strip_session_revisions(&expected_checked_json)
    );
    assert!(
        reopened
            .check_project_artifacts()
            .expect("check")
            .is_clean()
    );
}

#[test]
fn sim_case_adapter_fails_closed_on_invalid_inputs_and_unsaved_project() {
    let dir = Scratch::new("sim_fail_closed");
    let out_dir = dir.path("should_not_exist");
    let mut db = AssetDb::new();

    let valid = SimCaseSpec {
        name: "beam".to_owned(),
        preset_idx: 0,
        supported_strip: false,
        load_kn: 12.0,
        stiffness_gpa: 200.0,
        length_m: 2.0,
        check_mesh: false,
    };

    let bad_specs = [
        SimCaseSpec {
            name: "../escape".to_owned(),
            ..valid.clone()
        },
        SimCaseSpec {
            name: "con".to_owned(),
            ..valid.clone()
        },
        SimCaseSpec {
            name: "-flag".to_owned(),
            ..valid.clone()
        },
        SimCaseSpec {
            preset_idx: 3,
            ..valid.clone()
        },
        SimCaseSpec {
            load_kn: 0.0,
            ..valid.clone()
        },
        SimCaseSpec {
            load_kn: f32::NAN,
            ..valid.clone()
        },
        SimCaseSpec {
            stiffness_gpa: 0.5,
            ..valid.clone()
        },
        SimCaseSpec {
            length_m: 25.0,
            ..valid.clone()
        },
    ];
    for spec in bad_specs {
        let err = run_sim_case(&spec, &out_dir, &mut db).expect_err("invalid spec must fail");
        assert!(
            matches!(err, SimCaseAdapterError::InvalidSpec(_)),
            "{spec:?}: {err}"
        );
    }
    assert!(
        !out_dir.exists(),
        "invalid specs must not create output dir"
    );
    assert_eq!(db.asset_count(), 0, "invalid specs must not touch AssetDb");

    // Parent-dir traversal in out_dir is refused.
    let err = run_sim_case(&valid, &dir.0.join("../outside"), &mut db)
        .expect_err("traversal out_dir must fail");
    assert!(matches!(err, SimCaseAdapterError::InvalidSpec(_)), "{err}");

    // Unsaved project is refused before staging.
    let mut unsaved = DesktopStudioApp::new_cpu_preview();
    let err = unsaved
        .run_sim_live_case("beam", false)
        .expect_err("unsaved project must fail");
    assert!(err.contains("save the project first"), "{err}");
}

#[test]
fn geo_import_save_reopen_run_remembers_terrain_without_prior_live_run() {
    let dir = Scratch::new("geo_import_save_reopen");
    let project = dir.project("geo_import_only");
    let dem_a = dir.path("ridge_a.tif");
    write_dem(&dem_a, &make_dem(6, 5, 100.0, 40.0), "EPSG:32610");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&project).expect("save project");
    app.import_dem_from_path(&dem_a).expect("import DEM A");
    assert!(
        app.project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY).is_some(),
        "import must stage remembered terrain project doc immediately"
    );
    app.save_project().expect("save without live run");

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    let report = reopened.open_project_checked(&project).expect("reopen");
    assert!(report.is_clean(), "{report}");
    assert!(reopened.has_imported_geo_terrain());
    assert_eq!(
        reopened
            .remembered_geo_terrain()
            .expect("remembered")
            .map(|r| r.name),
        Some("ridge_a".to_owned())
    );

    let reply = script_reply(
        &mut reopened,
        "geo_live_terrain after_reopen",
        "geo_live_terrain",
    );
    assert!(reply.contains("cells=6x5"), "{reply}");
    assert!(reply.contains("relief_m=50.000"), "{reply}");
    assert!(
        reply.contains("source=imported;imported=ridge_a"),
        "{reply}"
    );
    assert!(
        reopened.mode_status.contains("imported ridge_a")
            && !reopened.mode_status.contains("no imported terrain"),
        "{}",
        reopened.mode_status
    );
    assert!(
        reopened
            .check_project_artifacts()
            .expect("check")
            .is_clean()
    );
}

#[test]
fn geo_import_a_run_import_b_save_reopen_runs_b_not_stale_a() {
    let dir = Scratch::new("geo_import_b_reopen");
    let project = dir.project("geo_ab");
    let dem_a = dir.path("ridge_a.tif");
    let dem_b = dir.path("basin_b.tif");
    write_dem(&dem_a, &make_dem(6, 5, 100.0, 40.0), "EPSG:32610");
    write_dem(&dem_b, &make_dem(9, 7, 450.0, 180.0), "EPSG:32610");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&project).expect("save project");
    app.import_dem_from_path(&dem_a).expect("import DEM A");
    let run_a = script_reply(&mut app, "geo_live_terrain run_a", "geo_live_terrain");
    assert!(
        run_a.contains("source=imported;imported=ridge_a"),
        "{run_a}"
    );

    // Import DEM B and save WITHOUT running geo_live_terrain on B first.
    app.import_dem_from_path(&dem_b).expect("import DEM B");
    app.save_project()
        .expect("save project after importing DEM B");

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    let report = reopened.open_project_checked(&project).expect("reopen");
    assert!(report.is_clean(), "{report}");
    assert_eq!(
        reopened
            .remembered_geo_terrain()
            .expect("remembered after reopen")
            .map(|r| r.name),
        Some("basin_b".to_owned())
    );

    let run_b = script_reply(&mut reopened, "geo_live_terrain run_b", "geo_live_terrain");
    assert!(run_b.contains("cells=9x7"), "{run_b}");
    assert!(run_b.contains("relief_m=225.000"), "{run_b}");
    assert!(
        run_b.contains("source=imported;imported=basin_b"),
        "{run_b}"
    );
    assert!(
        reopened.mode_status.contains("imported basin_b"),
        "{}",
        reopened.mode_status
    );
    assert!(
        reopened
            .check_project_artifacts()
            .expect("check")
            .is_clean()
    );
}

#[test]
fn geo_failed_sync_in_publish_live_rolls_back_files_and_keeps_index_clean() {
    let dir = Scratch::new("geo_sync_atomic");
    let project = dir.project("geo_atomic");
    let dem = dir.path("ridge_a.tif");
    write_dem(&dem, &make_dem(6, 5, 100.0, 40.0), "EPSG:32610");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.save_project_as(&project).expect("save project");
    app.import_dem_from_path(&dem).expect("import DEM");
    let _ = script_reply(&mut app, "geo_live_terrain baseline", "geo_live_terrain");
    let baseline_records = app.artifact_index().expect("baseline index").len();
    assert_eq!(baseline_records, 4);

    // Drop the staged geo_imported_terrain doc and fill every remaining studio-doc
    // slot so `sync_remembered_geo_terrain_doc` fails during `publish_live`.
    let _ = app.remove_project_doc(GEO_IMPORTED_TERRAIN_DOC_KEY);
    let mut padded = 0usize;
    while app
        .set_project_doc(&format!("pad_{padded}"), "x".to_owned())
        .is_ok()
    {
        padded += 1;
        assert!(padded < 128, "studio doc count limit should be bounded");
    }
    assert!(padded > 0);

    let err = app
        .run_script_text("geo_live_terrain rolled_back")
        .expect_err("publish_live must fail when terrain doc sync hits project limit");
    assert!(err.contains("limit"), "{err}");

    // Neither the artifact index nor disk may retain any entry from the failed publish.
    assert_eq!(
        app.artifact_index().expect("index after failure").len(),
        baseline_records
    );
    let failed_dir = project
        .parent()
        .unwrap()
        .join("geo_atomic_artifacts/live/geo/rolled_back");
    assert!(
        !failed_dir.exists(),
        "failed publish must not leave {} on disk",
        failed_dir.display()
    );
    assert!(app.check_project_artifacts().expect("check").is_clean());
}

#[test]
fn geo_river_canyon_and_all_presets_match_studio_synthetic_dem() {
    let dir = Scratch::new("geo_presets_shape");
    let project = dir.project("geo_presets");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Geo);
    app.save_project_as(&project).expect("save project");
    let seed = app.workspace.interactive.geo.seed;

    let mut reliefs = Vec::new();
    for expected_preset in ["alpine_ridge", "volcanic_caldera", "river_canyon"] {
        assert_eq!(app.workspace.interactive.geo.preset_name(), expected_preset);
        let run_name = format!("preset_{expected_preset}");
        let reply = script_reply(
            &mut app,
            &format!("geo_live_terrain {run_name}"),
            "geo_live_terrain",
        );
        assert!(reply.contains("cells=33x33"), "{reply}");
        assert!(
            reply.contains(&format!("source=preset;preset={expected_preset}")),
            "{reply}"
        );
        assert!(
            app.mode_status
                .contains(&format!("preset {expected_preset}"))
                && app.mode_status.contains("no imported terrain"),
            "{}",
            app.mode_status
        );

        let expected_asc =
            generate_synthetic_dem_ascii(expected_preset, 33, seed).expect("synthetic DEM");
        let expected_dem = DemGrid::from_ascii_grid(&expected_asc).expect("parse synthetic DEM");
        let expected_min = expected_dem
            .data
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min);
        let expected_max = expected_dem
            .data
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        let expected_relief = expected_max - expected_min;

        let meta_uri = format!("geo://terrain/{run_name}/metadata.json");
        let meta_rec = app
            .workspace
            .context
            .doc
            .db
            .get_by_uri(&meta_uri)
            .expect("published metadata.json");
        let meta_json = parse_json(std::str::from_utf8(&meta_rec.payload).expect("UTF-8"))
            .expect("valid metadata JSON");
        let stats = meta_json
            .as_object()
            .and_then(|o| o.get("elevation_stats"))
            .and_then(JsonValue::as_object)
            .expect("elevation_stats object");
        let got_min = stats.get("min_m").and_then(JsonValue::as_f64).unwrap();
        let got_max = stats.get("max_m").and_then(JsonValue::as_f64).unwrap();
        let got_relief = stats.get("relief_m").and_then(JsonValue::as_f64).unwrap();

        assert!(
            (got_min - expected_min).abs() < 1e-3,
            "{expected_preset}: min {got_min} vs {expected_min}"
        );
        assert!(
            (got_max - expected_max).abs() < 1e-3,
            "{expected_preset}: max {got_max} vs {expected_max}"
        );
        assert!(
            (got_relief - expected_relief).abs() < 1e-3,
            "{expected_preset}: relief {got_relief} vs {expected_relief}"
        );

        // Verify exact OBJ vertex elevations match the synthetic DEM grid.
        let obj_uri = format!("geo://terrain/{run_name}/terrain.obj");
        let obj_rec = app
            .workspace
            .context
            .doc
            .db
            .get_by_uri(&obj_uri)
            .expect("published terrain.obj");
        let obj_text = std::str::from_utf8(&obj_rec.payload).expect("UTF-8 OBJ");
        let z_vals: Vec<f64> = obj_text
            .lines()
            .filter_map(|line| line.strip_prefix("v "))
            .map(|coords| {
                coords
                    .split_whitespace()
                    .nth(2)
                    .expect("z coord")
                    .parse::<f64>()
                    .expect("finite z")
            })
            .collect();
        assert_eq!(z_vals.len(), expected_dem.data.len());
        for (idx, (&got_z, &exp_z)) in z_vals.iter().zip(&expected_dem.data).enumerate() {
            assert!(
                (got_z - exp_z).abs() < 1e-3,
                "{expected_preset}: cell {idx} z={got_z} != {exp_z}"
            );
        }

        if expected_preset == "river_canyon" {
            // Across the middle row, the river cuts a deep canyon trough well below
            // both the western and eastern plateau rims.
            let mid_row = &z_vals[16 * 33..17 * 33];
            let west_rim = mid_row[0];
            let east_rim = mid_row[32];
            let trough_min = mid_row.iter().copied().fold(f64::INFINITY, f64::min);
            assert!(
                west_rim - trough_min > 350.0 && east_rim - trough_min > 350.0,
                "river_canyon must cut a real canyon: west={west_rim:.1}m, trough={trough_min:.1}m, east={east_rim:.1}m"
            );
        }

        reliefs.push(got_relief);
        app.workspace.interactive.geo.cycle_preset();
    }

    assert!((reliefs[0] - reliefs[1]).abs() > 1.0, "{reliefs:?}");
    assert!((reliefs[0] - reliefs[2]).abs() > 1.0, "{reliefs:?}");
    assert!((reliefs[1] - reliefs[2]).abs() > 1.0, "{reliefs:?}");
    assert!(app.check_project_artifacts().expect("check").is_clean());
}
