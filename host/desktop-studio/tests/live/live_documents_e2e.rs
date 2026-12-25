//! W10-wire1: the live-document verbs `eda_live_thermal`, `geo_live_terrain`
//! and `dcc_live_bundle`, run through the real `broadsword-studio` binary and
//! through `run_script_text`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use desktop_studio::DesktopStudioApp;
use gis_core::DemGrid;
use gis_core::facade::GeoRaster;
use live_link::level::{LevelEntity, LevelEntityKind, PlayableLevel, TerrainHeightfield};

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");

/// Loads for every part of the reference board, plus one net current.
const BOARD_LOADS: &str = "J1=0.05:8 U1=0.6:1.8 C1=0:1.25 U2=0.02:1.75:5:4 R1=0.01:0.6 D1=0.02:0.8 \
                           @VIN_5V=0.3";

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w10_wire1_{label}_{}_{}",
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

    /// The project's folder, kept apart from scripts and inputs.
    fn project(&self) -> PathBuf {
        let folder = self.path("project");
        fs::create_dir_all(&folder).expect("create project dir");
        folder.join("demo.bssession")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs `script` in the real binary, from the scratch folder.
fn studio(dir: &Scratch, args: &[&str], script: &str) -> Output {
    let path = dir.path("run.bs");
    fs::write(&path, script).expect("write script");
    Command::new(STUDIO_BIN)
        .current_dir(&dir.0)
        .args(args)
        .arg("--script")
        .arg(&path)
        .output()
        .expect("start broadsword-studio")
}

fn studio_ok(dir: &Scratch, args: &[&str], script: &str) -> String {
    let out = studio(dir, args, script);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{script}\nstdout={stdout}\nstderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn studio_err(dir: &Scratch, args: &[&str], script: &str) -> String {
    let out = studio(dir, args, script);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success(), "{script} succeeded");
    assert!(!stderr.contains("panicked"), "{script}: {stderr}");
    stderr
}

/// Every file and folder below `root`, with file contents.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).expect("read folder") {
            let path = entry.expect("entry").path();
            let content = if path.is_dir() {
                folders.push(path.clone());
                None
            } else {
                Some(fs::read(&path).expect("read file"))
            };
            found.insert(path, content);
        }
    }
    found
}

fn dem(base_m: f64) -> DemGrid {
    DemGrid {
        ncols: 6,
        nrows: 5,
        xllcorner: 595_600.0,
        yllcorner: 5_181_050.0,
        cellsize: 30.0,
        nodata: -9999.0,
        data: (0..30)
            .map(|i| base_m + f64::from(i * i % 17) * 2.5)
            .collect(),
    }
}

fn write_dem(path: &Path, grid: &DemGrid, crs: &str) {
    GeoRaster::from_dem_grid(grid, crs)
        .expect("raster")
        .write_geotiff(path)
        .expect("write GeoTIFF");
}

fn level() -> PlayableLevel {
    let entity = |id, name: &str, kind, pos, speed| LevelEntity {
        id,
        name: name.to_owned(),
        kind,
        pos,
        yaw: 0.0,
        speed,
    };
    let mut level = PlayableLevel::new("courtyard");
    level.player_spawn = [-12.0, 0.0, 12.0];
    level.entities = vec![
        entity(
            1,
            "spawn",
            LevelEntityKind::PlayerSpawn,
            [-12.0, 0.0, 12.0],
            0.0,
        ),
        entity(2, "gem", LevelEntityKind::Crystal, [9.0, 1.0, -9.0], 0.0),
        entity(
            3,
            "drone",
            LevelEntityKind::PatrolDrone,
            [6.0, 1.5, 6.0],
            4.5,
        ),
    ];
    level
}

fn text(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
}

/// The files each verb leaves, relative to the project folder.
const EXPECTED_FILES: &[&str] = &[
    "demo_artifacts/live/eda/board/board.json",
    "demo_artifacts/live/eda/board/drc_report.json",
    "demo_artifacts/live/eda/board/manifest.json",
    "demo_artifacts/live/eda/board/pcb_enclosure.obj",
    "demo_artifacts/live/eda/board/thermal_heatmap.png",
    "demo_artifacts/live/eda/board/thermal_hotspots.csv",
    "demo_artifacts/live/eda/board/thermal_hotspots.json",
    "demo_artifacts/live/game/arena/bundle_manifest.json",
    "demo_artifacts/live/game/arena/input_tape.bswtape",
    "demo_artifacts/live/game/arena/level.bslevel",
    "demo_artifacts/live/game/arena/replay_report.json",
    "demo_artifacts/live/game/arena/runtime.bswgame",
    "demo_artifacts/live/geo/ridge/ridge_metadata.json",
    "demo_artifacts/live/geo/ridge/ridge_profile.csv",
    "demo_artifacts/live/geo/ridge/ridge_relief.png",
    "demo_artifacts/live/geo/ridge/ridge_terrain.obj",
];

#[test]
fn binary_authors_runs_saves_and_reopens_all_three_verbs() {
    let dir = Scratch::new("flow");
    let project = dir.project();
    let level_path = dir.path("courtyard.bslevel");
    level().save_to_path(&level_path).expect("save level");
    // The space checks that quoted paths reach the verb whole.
    let dem_path = dir.path("small ridge.tif");
    write_dem(&dem_path, &dem(100.0), "EPSG:32610");

    let stdout = studio_ok(
        &dir,
        &["--level", text(&level_path)],
        &format!(
            "switch_mode eda\n\
             eda_doc_new_reference\n\
             eda_doc_route\n\
             project_save_as \"{}\"\n\
             eda_live_thermal board {BOARD_LOADS}\n\
             geo_live_terrain ridge \"{}\"\n\
             dcc_live_bundle arena 45\n\
             query artifacts\n\
             project_save\n",
            project.display(),
            dem_path.display()
        ),
    );
    for expected in [
        "power_w=0.7",
        "files=7;dir=demo_artifacts/live/eda/board",
        "mesh=geo://terrain/ridge/terrain.obj",
        "cells=6x5",
        "files=4;dir=demo_artifacts/live/geo/ridge",
        "entities=3;ticks=45;bit_exact=true",
        "files=5;dir=demo_artifacts/live/game/arena",
        "artifacts=records=16;intact=16;bad=0",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout}"
        );
    }

    let folder = project.parent().expect("project folder");
    let saved = snapshot(folder);
    let mut files: Vec<String> = saved
        .iter()
        .filter(|(_, content)| content.is_some())
        .map(|(path, _)| {
            let relative = path.strip_prefix(folder).expect("inside the project");
            relative.to_string_lossy().replace('\\', "/")
        })
        .filter(|path| path != "demo.bssession")
        .collect();
    files.sort();
    assert_eq!(files, EXPECTED_FILES);
    let bundled =
        PlayableLevel::load_from_path(&folder.join("demo_artifacts/live/game/arena/level.bslevel"))
            .expect("bundled level");
    let mut names: Vec<_> = bundled.entities.iter().map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["drone", "gem", "spawn"]);

    // A second process sees the same board and records, and changes nothing.
    let reopened = studio_ok(
        &dir,
        &["--session", text(&project)],
        "query artifacts\nswitch_mode eda\nquery eda_doc\n",
    );
    assert!(
        reopened.contains("artifacts=records=16;intact=16;bad=0"),
        "{reopened}"
    );
    assert!(reopened.contains("sensor_ldo_rev1"), "{reopened}");
    assert_eq!(snapshot(folder), saved);

    let mut app = DesktopStudioApp::new_cpu_preview();
    let report = app.open_project_checked(&project).expect("reopen");
    assert!(report.is_clean(), "{report}");
    let index = app.artifact_index().expect("index");
    let mut indexed: Vec<_> = index.records().map(|r| r.path()).collect();
    indexed.sort_unstable();
    assert_eq!(indexed, EXPECTED_FILES);

    // The reopened board is live: running it again updates the same records.
    let rerun = studio_ok(
        &dir,
        &["--session", text(&project)],
        &format!("eda_live_thermal board {BOARD_LOADS}\nquery artifacts\n"),
    );
    assert!(
        rerun.contains("artifacts=records=16;intact=16;bad=0"),
        "{rerun}"
    );
    assert_eq!(snapshot(folder), saved);
}

#[test]
fn bad_input_fails_closed_and_leaves_no_files() {
    let dir = Scratch::new("bad");
    let project = dir.project();
    let good_level = dir.path("good.bslevel");
    level().save_to_path(&good_level).expect("save level");
    let mut hilly = level();
    hilly.heightfield = Some(TerrainHeightfield {
        ncols: 2,
        nrows: 2,
        heights: vec![0.0, 1.0, 2.0, 3.0],
    });
    let hilly_level = dir.path("hilly.bslevel");
    hilly.save_to_path(&hilly_level).expect("save level");
    let text_dem = dir.path("text.tif");
    fs::write(&text_dem, "ncols 2").expect("write text");
    let mut hole = dem(10.0);
    hole.data[7] = hole.nodata;
    let hole_dem = dir.path("hole.tif");
    write_dem(&hole_dem, &hole, "EPSG:32610");
    // US survey feet: the adapter accepts it and the bridge refuses it, so this
    // one fails in the background job.
    let feet_dem = dir.path("feet.tif");
    write_dem(&feet_dem, &dem(10.0), "EPSG:2927");
    let good_dem = dir.path("good.tif");
    write_dem(&good_dem, &dem(10.0), "EPSG:32610");

    studio_ok(
        &dir,
        &[],
        &format!(
            "switch_mode eda\neda_doc_new_reference\neda_doc_route\nproject_save_as \"{}\"\n",
            project.display()
        ),
    );
    let folder = project.parent().expect("project folder");
    let before = snapshot(folder);
    assert_eq!(before.len(), 1, "only the project file");

    let geo = |name: &str, path: &Path| format!("geo_live_terrain {name} \"{}\"", path.display());
    let missing_dem = dir.path("absent.tif");
    let with_level = |level: &Path| vec!["--level".to_owned(), text(level).to_owned()];
    for (extra, line, expected) in [
        (vec![], "eda_live_thermal board".to_owned(), "usage: "),
        (
            vec![],
            "eda_live_thermal board U1=0.6:1.8".to_owned(),
            "missing required power_w and height_mm",
        ),
        (
            vec![],
            format!("eda_live_thermal board {BOARD_LOADS} X9=1:1"),
            "X9",
        ),
        (
            vec![],
            format!("eda_live_thermal board {BOARD_LOADS} U1=1:1"),
            "'U1' is given twice",
        ),
        (
            vec![],
            "eda_live_thermal board U1=hot:1".to_owned(),
            "bad component load 'hot'",
        ),
        (
            vec![],
            format!("eda_live_thermal ../board {BOARD_LOADS}"),
            "bad name",
        ),
        (vec![], geo("ridge", &missing_dem), "absent.tif"),
        (vec![], geo("ridge", &text_dem), "not a TIFF"),
        (vec![], geo("ridge", &hole_dem), "NODATA"),
        (vec![], geo("ridge", &feet_dem), "bridge execution failed: "),
        (vec![], geo("con", &good_dem), "bad name"),
        (vec![], "dcc_live_bundle arena".to_owned(), "entity count 0"),
        (
            with_level(&good_level),
            "dcc_live_bundle arena 0".to_owned(),
            "sim_ticks 0",
        ),
        (
            with_level(&good_level),
            "dcc_live_bundle arena soon".to_owned(),
            "bad ticks",
        ),
        (
            with_level(&hilly_level),
            "dcc_live_bundle arena".to_owned(),
            "heightfield",
        ),
    ] {
        let mut args = vec!["--session", text(&project)];
        args.extend(extra.iter().map(String::as_str));
        let error = studio_err(&dir, &args, &line);
        assert!(error.contains("script line 1: "), "{line}: {error}");
        assert!(error.contains(expected), "{line}: {error}");
        assert_eq!(snapshot(folder), before, "{line}");
    }
}

#[test]
fn verbs_need_a_saved_project() {
    let dir = Scratch::new("untitled");
    let dem_path = dir.path("ridge.tif");
    write_dem(&dem_path, &dem(10.0), "EPSG:32610");
    let line = format!("geo_live_terrain ridge \"{}\"", dem_path.display());
    let error = studio_err(&dir, &[], &line);
    assert!(error.contains("save the project first"), "{error}");
    let names: Vec<_> = snapshot(&dir.0).into_keys().collect();
    assert_eq!(names, [dir.path("ridge.tif"), dir.path("run.bs")]);
}

/// An app with a saved project and the test level open.
fn app_with_project(project: &Path) -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.apply_playable_level(&level()).expect("apply level");
    app.save_project_as(project).expect("save project");
    app
}

#[test]
fn success_updates_the_asset_db_and_failure_does_not() {
    let dir = Scratch::new("db");
    let project = dir.project();
    let folder = project.parent().expect("project folder");
    let mut app = app_with_project(&project);
    app.run_script_text("dcc_live_bundle arena 30")
        .expect("bundle");

    let index = app.artifact_index().expect("index");
    assert_eq!(index.len(), 5);
    let db = &app.workspace.context.doc.db;
    for record in index.records() {
        let asset = db.get_by_uri(record.uri()).expect("indexed asset");
        let on_disk = fs::read(folder.join(record.path())).expect("indexed file");
        assert_eq!(*asset.payload, on_disk, "{}", record.uri());
    }
    let manifest = db
        .get_by_uri("game://bundles/arena/bundle_manifest.json")
        .expect("manifest");
    assert!(!db.dependencies(manifest.id).is_empty());

    let feet_dem = dir.path("feet.tif");
    write_dem(&feet_dem, &dem(10.0), "EPSG:2927");
    let files = snapshot(folder);
    let assets = app.workspace.context.doc.db.asset_count();
    for line in [
        format!("geo_live_terrain ridge \"{}\"", feet_dem.display()),
        "dcc_live_bundle arena 9999".to_owned(),
    ] {
        app.run_script_text(&line).expect_err(&line);
        assert_eq!(app.workspace.context.doc.db.asset_count(), assets, "{line}");
        assert_eq!(app.artifact_index().expect("index"), index, "{line}");
        assert_eq!(snapshot(folder), files, "{line}");
    }
}

#[test]
fn a_failed_publish_restores_the_previous_run() {
    let dir = Scratch::new("restore");
    let project = dir.project();
    let folder = project.parent().expect("project folder");
    let mut app = app_with_project(&project);
    let (first, second) = (dir.path("first.tif"), dir.path("second.tif"));
    write_dem(&first, &dem(10.0), "EPSG:32610");
    write_dem(&second, &dem(500.0), "EPSG:32610");
    let line = |path: &Path| format!("geo_live_terrain ridge \"{}\"", path.display());
    app.run_script_text(&line(&first)).expect("first run");

    // The metadata file is published last, so the others are replaced by then.
    let metadata = folder.join("demo_artifacts/live/geo/ridge/ridge_metadata.json");
    fs::remove_file(&metadata).expect("remove metadata");
    fs::create_dir(&metadata).expect("block metadata");
    let files = snapshot(folder);
    let index = app.artifact_index().expect("index");
    let mesh = |app: &DesktopStudioApp| {
        let db = &app.workspace.context.doc.db;
        let record = db.get_by_uri("geo://terrain/ridge/terrain.obj");
        record.expect("mesh").payload.to_vec()
    };
    let old_mesh = mesh(&app);

    let error = app
        .run_script_text(&line(&second))
        .expect_err("blocked publish");
    assert!(error.contains("not a regular file"), "{error}");
    assert_eq!(snapshot(folder), files);
    assert_eq!(app.artifact_index().expect("index"), index);
    assert_eq!(mesh(&app), old_mesh);

    fs::remove_dir(&metadata).expect("unblock metadata");
    app.run_script_text(&line(&second)).expect("second run");
    assert_ne!(mesh(&app), old_mesh);
    let report = app.check_project_artifacts().expect("check");
    assert!(report.is_clean(), "{report}");
}

#[cfg(unix)]
#[test]
fn a_linked_artifact_folder_is_refused() {
    let dir = Scratch::new("link");
    let project = dir.project();
    let folder = project.parent().expect("project folder");
    let mut app = app_with_project(&project);
    let outside = dir.path("outside");
    fs::create_dir(&outside).expect("create outside");
    std::os::unix::fs::symlink(&outside, folder.join("demo_artifacts")).expect("link");
    let error = app
        .run_script_text("dcc_live_bundle arena")
        .expect_err("linked folder");
    assert!(error.contains("is not a real folder"), "{error}");
    assert!(snapshot(&outside).is_empty());
}
