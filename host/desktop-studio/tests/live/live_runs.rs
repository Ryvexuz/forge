//! W15-A: live runs started from the Studio window run in the background, can
//! overlap and be cancelled, and never write into a project that is not open.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use desktop_studio::jobs_panel::JobStatus;
use desktop_studio::modes_ui::{JobsPanelAction, ModeUiAction};
use desktop_studio::win32_host::{HostEvent, HostKey, translate_key_down};
use desktop_studio::{DesktopStudioApp, StudioDoc};
use gis_core::DemGrid;
use gis_core::facade::GeoRaster;
use live_link::level::{LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel};
use window_input::latency::FakeClock;

const TIMEOUT: Duration = Duration::from_secs(120);
const VK_TAB: usize = 0x09;
const VK_ENTER: usize = 0x0D;
const VK_ESCAPE: usize = 0x1B;

/// Files `dcc_live_bundle` and `geo_live_terrain` leave.
const BUNDLE_FILES: usize = 5;
const TERRAIN_FILES: usize = 4;

/// Temporary folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "forge_w15a_{label}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    /// A project file in a folder of its own.
    fn project(&self, name: &str) -> PathBuf {
        let folder = self.0.join(name);
        fs::create_dir_all(&folder).expect("create project dir");
        folder.join(format!("{name}.bssession"))
    }

    fn dem(&self, crs: &str) -> PathBuf {
        let path = self.0.join("ridge.tif");
        let grid = DemGrid {
            ncols: 6,
            nrows: 5,
            xllcorner: 595_600.0,
            yllcorner: 5_181_050.0,
            cellsize: 30.0,
            nodata: -9999.0,
            data: (0..30)
                .map(|i| 100.0 + f64::from(i * i % 17) * 2.5)
                .collect(),
        };
        GeoRaster::from_dem_grid(&grid, crs)
            .expect("raster")
            .write_geotiff(&path)
            .expect("write GeoTIFF");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn level() -> PlayableLevel {
    let mut level = PlayableLevel::new("courtyard");
    level.player_spawn = [-12.0, 0.0, 12.0];
    level.entities = vec![
        LevelEntity {
            id: 1,
            name: "spawn".into(),
            kind: LevelEntityKind::PlayerSpawn,
            pos: [-12.0, 0.0, 12.0],
            yaw: 0.0,
            speed: 0.0,
        },
        LevelEntity {
            id: 2,
            name: "drone".into(),
            kind: LevelEntityKind::PatrolDrone,
            pos: [6.0, 1.5, 6.0],
            yaw: 0.0,
            speed: 4.5,
        },
    ];
    level
}

/// Every file and folder below `root`, with file contents.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        // A worker may be clearing its folder meanwhile.
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let content = if path.is_dir() {
                folders.push(path.clone());
                None
            } else {
                fs::read(&path).ok()
            };
            found.insert(path, content);
        }
    }
    found
}

/// Waits until `folder` holds exactly what `before` does.
fn wait_until_unchanged(folder: &Path, before: &BTreeMap<PathBuf, Option<Vec<u8>>>, what: &str) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let now = snapshot(folder);
        if now == *before {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: left {:?}",
            now.keys().collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Keeps the pool's only worker busy, so later jobs stay queued.
struct Gate(Sender<()>);

impl Gate {
    fn close(app: &mut DesktopStudioApp) -> Self {
        let (release, wait) = channel();
        app.bg_pool.set_max_concurrent(1);
        app.bg_pool
            .spawn_job("gate", move |_| {
                let _ = wait.recv();
                Ok("open".into())
            })
            .expect("spawn gate");
        Self(release)
    }

    fn open(self) {
        self.0.send(()).expect("gate is waiting");
    }
}

/// Studio with a saved project, driven by the events its window sends.
struct Host {
    app: DesktopStudioApp,
    clock: FakeClock,
}

impl Host {
    fn with_project(project: &Path) -> Self {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.apply_playable_level(&level()).expect("apply level");
        // Outside the project's folder. New and Open refuse an unsaved level.
        let scratch = project.ancestors().nth(2).expect("scratch dir");
        app.export_level_to_path(&scratch.join("courtyard.bslevel"))
            .expect("save level");
        app.save_project_as(project).expect("save project");
        Self {
            app,
            clock: FakeClock::new(1_000),
        }
    }

    fn send(&mut self, ev: HostEvent) {
        assert!(self.app.handle_window_event(ev, &self.clock).0, "{ev:?}");
    }

    fn key(&mut self, key: HostKey) {
        let captured = self.app.command_palette.is_open() || self.app.jobs_panel.is_open();
        self.send(translate_key_down(HostKey { captured, ..key }).expect("a key event"));
    }

    fn vk(&mut self, vk: usize) {
        self.key(HostKey {
            vk,
            ..HostKey::default()
        });
    }

    /// Runs `verb args` from the command palette.
    fn palette(&mut self, verb: &str, args: &str) {
        self.key(HostKey {
            vk: 'P' as usize,
            ctrl: true,
            shift: true,
            ..HostKey::default()
        });
        assert!(self.app.command_palette.is_open());
        verb.chars().for_each(|c| self.send(HostEvent::TextChar(c)));
        self.vk(VK_TAB);
        assert_eq!(self.app.command_palette.argument_entry(), Some((verb, "")));
        args.chars().for_each(|c| self.send(HostEvent::TextChar(c)));
        self.vk(VK_ENTER);
        // A refused command brings the palette back with its message.
        if self.app.command_palette.is_open() {
            self.vk(VK_ESCAPE);
        }
    }

    fn start_bundle(&mut self, args: &str) -> u64 {
        self.palette("dcc_live_bundle", args);
        self.started()
    }

    fn start_terrain(&mut self, dem: &Path) -> u64 {
        self.palette("geo_live_terrain", &format!("ridge \"{}\"", dem.display()));
        self.started()
    }

    /// The job the last command started.
    fn started(&self) -> u64 {
        let status = &self.app.mode_status;
        assert!(status.starts_with("Started live run "), "{status}");
        let id = status.rsplit_once('#').expect("job number").1;
        id.trim_end_matches(')').parse().expect("job number")
    }

    fn panel(&mut self, action: JobsPanelAction) {
        self.app
            .execute_mode_ui_action(ModeUiAction::JobsPanel(action))
            .expect("jobs panel action");
    }

    /// Cancels `job` from the jobs panel. `false` if it finished first.
    fn cancel(&mut self, job: u64) -> bool {
        if !self.app.jobs_panel.is_open() {
            self.panel(JobsPanelAction::Toggle);
        }
        self.panel(JobsPanelAction::Refresh);
        let mut rows = self.app.jobs_panel.jobs().iter();
        let row = rows.position(|row| row.job_id == job).expect("job row");
        self.panel(JobsPanelAction::SelectRow(row));
        self.panel(JobsPanelAction::Cancel);
        self.panel(JobsPanelAction::Toggle);
        self.app.mode_status == format!("cancelled job #{job}")
    }

    fn render(&mut self) {
        self.app.step_and_render().expect("render");
    }

    /// Draws frames until `done`.
    fn render_until(&mut self, what: &str, done: impl Fn(&DesktopStudioApp) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.render();
            if done(&self.app) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{what}: {}",
                self.app.mode_status
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Waits for the worker without drawing a frame, so nothing is published.
    fn wait_for_worker(&self, job: u64) {
        let deadline = Instant::now() + TIMEOUT;
        while !self.app.bg_pool.job_info(job).expect("job").completed {
            assert!(Instant::now() < deadline, "job {job} did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_until_running(&self, job: u64) {
        let deadline = Instant::now() + TIMEOUT;
        while self.app.bg_pool.job_info(job).expect("job").progress == 0.0 {
            assert!(Instant::now() < deadline, "job {job} did not start");
            std::thread::yield_now();
        }
    }

    fn artifacts(&self) -> usize {
        self.app.artifact_index().expect("index").len()
    }
}

#[test]
fn overlapping_runs_keep_both_sets_of_index_entries() {
    let dir = Scratch::new("overlap");
    let project = dir.project("demo");
    let dem = dir.dem("EPSG:32610");
    let mut host = Host::with_project(&project);

    let gate = Gate::close(&mut host.app);
    let bundle = host.start_bundle("arena 30");
    let terrain = host.start_terrain(&dem);
    // Both have started, and frames go on without them.
    host.render();
    for job in [bundle, terrain] {
        assert!(!host.app.bg_pool.job_info(job).expect("job").completed);
    }
    assert_eq!(host.artifacts(), 0);

    gate.open();
    host.render_until("both runs", |app| {
        app.artifact_index().expect("index").len() == BUNDLE_FILES + TERRAIN_FILES
    });
    let index = host.app.artifact_index().expect("index");
    for record in index.records() {
        let db = &host.app.workspace.context.doc.db;
        assert!(db.get_by_uri(record.uri()).is_some(), "{}", record.uri());
    }
    let report = host.app.check_project_artifacts().expect("check");
    assert_eq!(report.intact, BUNDLE_FILES + TERRAIN_FILES, "{report}");
    assert!(report.is_clean(), "{report}");

    // Both sets are saved with the project.
    host.app.save_project().expect("save");
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    let report = reopened.open_project_checked(&project).expect("reopen");
    assert_eq!(report.intact, BUNDLE_FILES + TERRAIN_FILES, "{report}");
}

#[test]
fn a_script_waits_for_its_run_while_a_ui_run_is_unpublished() {
    let dir = Scratch::new("script");
    let dem = dir.dem("EPSG:32610");
    let mut host = Host::with_project(&dir.project("demo"));
    let bundle = host.start_bundle("arena 30");
    host.wait_for_worker(bundle);
    assert_eq!(host.artifacts(), 0, "published without a frame");

    let line = format!(
        "geo_live_terrain ridge \"{}\"\nquery artifacts",
        dem.display()
    );
    let out = host.app.run_script_text(&line).expect("script");
    let reply = |key: &str| {
        let found = out.queries.iter().find(|(k, _)| k == key);
        found.map(|(_, reply)| reply.clone()).expect("reply")
    };
    assert!(reply("geo_live_terrain").contains("files=4;dir="));
    assert_eq!(reply("artifacts"), "records=4;intact=4;bad=0");

    host.render();
    assert_eq!(host.artifacts(), BUNDLE_FILES + TERRAIN_FILES);
    assert!(host.app.check_project_artifacts().unwrap().is_clean());
}

#[test]
fn a_second_run_with_the_same_name_is_refused_while_active() {
    let dir = Scratch::new("same_name");
    let mut host = Host::with_project(&dir.project("demo"));
    let gate = Gate::close(&mut host.app);
    let first = host.start_bundle("arena 30");
    let jobs = host.app.bg_pool.total_count();

    host.palette("dcc_live_bundle", "arena 60");
    let refusal = format!("live run game/arena is already running (job #{first})");
    assert!(
        host.app.mode_status.contains(&refusal),
        "{}",
        host.app.mode_status
    );
    let error = host
        .app
        .run_script_text("dcc_live_bundle arena 60")
        .expect_err("a script is refused too");
    assert!(error.contains(&refusal), "{error}");
    assert_eq!(host.app.bg_pool.total_count(), jobs);

    // Another name is fine, and the name is free again once the run is done.
    host.start_bundle("yard 30");
    gate.open();
    host.render_until("both names", |app| {
        app.artifact_index().expect("index").len() == 2 * BUNDLE_FILES
    });
    host.app
        .run_script_text("dcc_live_bundle arena 60")
        .expect("the name is free");
    assert_eq!(host.artifacts(), 2 * BUNDLE_FILES);
}

#[test]
fn a_bundle_never_starts_over_its_reopened_level() {
    let dir = Scratch::new("open_level");
    let project = dir.project("demo");
    let folder = project.parent().unwrap();
    let mut host = Host::with_project(&project);
    host.app
        .run_script_text("dcc_live_bundle arena 30")
        .unwrap();
    let bundled = folder.join("demo_artifacts/live/game/arena/level.bslevel");
    host.app.load_level_from_path(&bundled).unwrap();
    host.app.run_script_text("set_biome volcanic").unwrap();
    assert!(host.app.dirty_documents().contains(&StudioDoc::Terrain));
    let files = snapshot(folder);
    let index = host.app.artifact_index().unwrap();
    let assets = host.app.workspace.context.doc.db.asset_count();
    let jobs = host.app.bg_pool.total_count();

    let error = host
        .app
        .run_script_text("dcc_live_bundle arena 60")
        .expect_err("the bundle holds the open level");
    assert!(
        error.contains("open level") && error.contains("level.bslevel"),
        "{error}"
    );
    host.palette("dcc_live_bundle", "arena 60");
    let status = &host.app.mode_status;
    assert!(status.contains("open level"), "{status}");
    // Refused before any job or staging folder exists.
    assert_eq!(host.app.bg_pool.total_count(), jobs);
    assert_eq!(snapshot(folder), files);
    assert_eq!(host.app.artifact_index().unwrap(), index);
    assert_eq!(host.app.workspace.context.doc.db.asset_count(), assets);

    // Another name receives the edit, which is still not a save.
    host.app.run_script_text("dcc_live_bundle yard 60").unwrap();
    let yard = folder.join("demo_artifacts/live/game/yard/level.bslevel");
    let copy = PlayableLevel::load_from_path(&yard).unwrap();
    assert_eq!(copy.biome, LevelBiome::Volcanic);
    assert_eq!(fs::read(&bundled).ok(), files[&bundled]);
    assert!(host.app.dirty_documents().contains(&StudioDoc::Terrain));

    // Saving the level elsewhere releases the bundled one.
    host.app
        .export_level_to_path(&dir.0.join("elsewhere.bslevel"))
        .unwrap();
    host.app
        .run_script_text("dcc_live_bundle arena 60")
        .expect("the bundle no longer holds the open level");
    let replaced = PlayableLevel::load_from_path(&bundled).unwrap();
    assert_eq!(replaced.biome, LevelBiome::Volcanic);
}

#[test]
fn a_bundle_rechecks_the_open_level_at_publication() {
    let dir = Scratch::new("open_level_late");
    let project = dir.project("demo");
    let folder = project.parent().unwrap();
    let mut host = Host::with_project(&project);
    host.app
        .run_script_text("dcc_live_bundle arena 30")
        .unwrap();
    let bundled = folder.join("demo_artifacts/live/game/arena/level.bslevel");
    let files = snapshot(folder);
    let index = host.app.artifact_index().unwrap();

    host.app.run_script_text("set_biome volcanic").unwrap();
    let source = host.app.export_playable_level("arena");
    let job = host.start_bundle("arena 60");
    host.wait_for_worker(job);
    // The worker is ready, but no frame has published it. Open the bundled
    // level and repeat the edit, so that the run's own source is unchanged.
    host.app.load_level_from_path(&bundled).unwrap();
    host.app.run_script_text("set_biome volcanic").unwrap();
    assert_eq!(host.app.export_playable_level("arena"), source);
    let assets = host.app.workspace.context.doc.db.asset_count();

    host.render();
    let status = &host.app.mode_status;
    assert!(
        status.contains("Live run game/arena failed") && status.contains("open level"),
        "{status}"
    );
    assert_eq!(snapshot(folder), files);
    assert_eq!(host.app.artifact_index().unwrap(), index);
    assert_eq!(host.app.workspace.context.doc.db.asset_count(), assets);
    assert!(host.app.dirty_documents().contains(&StudioDoc::Terrain));
}

/// Edits the open level and saves it over `path`, which the level was opened from.
fn save_volcanic(app: &mut DesktopStudioApp, path: &Path) {
    app.load_level_from_path(path).unwrap();
    app.run_script_text("set_biome volcanic").unwrap();
    app.export_level_to_path(path).unwrap();
    assert_eq!(biome(path), LevelBiome::Volcanic);
}

fn biome(path: &Path) -> LevelBiome {
    PlayableLevel::load_from_path(path).unwrap().biome
}

#[test]
fn a_demo_bundle_never_replaces_its_reopened_level() {
    let dir = Scratch::new("demo_open_level");
    let project = dir.project("demo");
    let folder = project.parent().unwrap();
    let mut host = Host::with_project(&project);
    host.app
        .run_script_text("dcc_game_bundle arena 30")
        .unwrap();
    let bundled = folder.join("demo_artifacts/game/arena/level.bslevel");
    let demo = fs::read(&bundled).unwrap();
    save_volcanic(&mut host.app, &bundled);
    let files = snapshot(folder);
    let assets = host.app.workspace.context.doc.db.asset_count();

    let error = host
        .app
        .run_script_text("dcc_game_bundle arena 60")
        .expect_err("the bundle holds the open level");
    assert!(
        error.contains("open level") && error.contains("level.bslevel"),
        "{error}"
    );
    assert_eq!(snapshot(folder), files);

    // A cached workflow step takes the same route.
    let manifest = dir.0.join("bundle.json");
    fs::write(
        &manifest,
        r#"{"schema":"forge.workflow.v1","name":"bundle","description":"Demo bundle","steps":[{"id":"level","studio":"dcc","verb":"dcc_game_bundle","args":["arena","60"],"depends_on":[],"produces":["game://bundles/arena/bundle_manifest.json"]}]}"#,
    )
    .unwrap();
    let error = host
        .app
        .run_script_text(&format!(
            "workflow_run_cached '{}' '{}'",
            manifest.display(),
            dir.0.join("journal.json").display()
        ))
        .expect_err("the step would replace the open level");
    assert!(error.contains("open level"), "{error}");
    assert_eq!(snapshot(folder), files);
    assert_eq!(host.app.workspace.context.doc.db.asset_count(), assets);

    // Another name stays available.
    host.app.run_script_text("dcc_game_bundle yard 30").unwrap();
    assert_eq!(fs::read(&bundled).ok(), files[&bundled]);

    // Saving the level elsewhere releases the bundled one.
    let elsewhere = dir.0.join("elsewhere.bslevel");
    host.app.export_level_to_path(&elsewhere).unwrap();
    host.app
        .run_script_text("dcc_game_bundle arena 60")
        .expect("the bundle no longer holds the open level");
    assert_eq!(fs::read(&bundled).unwrap(), demo);
    assert_eq!(biome(&elsewhere), LevelBiome::Volcanic);
}

#[test]
fn a_demo_bundle_keeps_an_open_level_that_is_a_hard_link_to_its_old_file() {
    let dir = Scratch::new("demo_hard_link");
    let project = dir.project("demo");
    let mut host = Host::with_project(&project);
    host.app
        .run_script_text("dcc_game_bundle arena 30")
        .unwrap();
    let bundled = project
        .parent()
        .unwrap()
        .join("demo_artifacts/game/arena/level.bslevel");
    let demo = fs::read(&bundled).unwrap();
    save_volcanic(&mut host.app, &bundled);
    let kept = dir.0.join("kept.bslevel");
    fs::hard_link(&bundled, &kept).unwrap();
    host.app.load_level_from_path(&kept).unwrap();

    // The two names are independent. Only the bundled one is replaced.
    host.app
        .run_script_text("dcc_game_bundle arena 30")
        .unwrap();
    assert_eq!(fs::read(&bundled).unwrap(), demo);
    assert_eq!(biome(&kept), LevelBiome::Volcanic);
}

#[test]
fn an_asset_bundle_export_never_replaces_its_reopened_level() {
    let dir = Scratch::new("export_open_level");
    let project = dir.project("demo");
    let folder = project.parent().unwrap();
    let mut host = Host::with_project(&project);
    host.app
        .run_script_text("dcc_game_bundle arena 30")
        .unwrap();
    let export = "dev_asset_bundle_export kit game/arena/level.bslevel";
    host.app.run_script_text(export).unwrap();
    let copy = folder.join("demo_artifacts/bundles/kit/artifacts/game/arena/level.bslevel");
    let demo = fs::read(&copy).unwrap();
    save_volcanic(&mut host.app, &copy);
    let files = snapshot(folder);

    let error = host
        .app
        .run_script_text(export)
        .expect_err("the export holds the open level");
    assert!(
        error.contains("open level") && error.contains("level.bslevel"),
        "{error}"
    );
    assert_eq!(snapshot(folder), files);

    // Neither another bundle nor an export without that file replaces it.
    host.app
        .run_script_text("dev_asset_bundle_export spare game/arena/level.bslevel")
        .unwrap();
    host.app
        .run_script_text("dev_asset_bundle_export kit")
        .unwrap();
    assert_eq!(fs::read(&copy).ok(), files[&copy]);

    // Saving the level elsewhere releases the exported one.
    host.app
        .export_level_to_path(&dir.0.join("elsewhere.bslevel"))
        .unwrap();
    host.app.run_script_text(export).unwrap();
    assert_eq!(fs::read(&copy).unwrap(), demo);
}

/// How far a run has got when the project changes.
#[derive(Clone, Copy, Debug)]
enum Stage {
    Queued,
    Running,
    Unpublished,
}

/// What the user does while the run is active.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    New,
    Open,
    SaveAs,
    Close,
}

/// Makes `change` at every stage of a run and requires that neither project
/// gets any of its files, index entries or assets.
fn check_change(change: Change) {
    for stage in [Stage::Queued, Stage::Running, Stage::Unpublished] {
        let what = format!("{change:?} while {stage:?}");
        let dir = Scratch::new("switch");
        let (old, new) = (dir.project("old"), dir.project("new"));
        if change != Change::SaveAs {
            Host::with_project(&new);
        }
        let mut host = Host::with_project(&old);
        let (old_dir, new_dir) = (old.parent().unwrap(), new.parent().unwrap());
        let old_files = snapshot(old_dir);

        let gate = matches!(stage, Stage::Queued).then(|| Gate::close(&mut host.app));
        let job = host.start_bundle("arena 600");
        match stage {
            Stage::Queued => {}
            Stage::Running => host.wait_until_running(job),
            Stage::Unpublished => host.wait_for_worker(job),
        }
        assert_ne!(snapshot(old_dir), old_files, "{what}: nothing is staged");

        match change {
            Change::New => host.app.new_project().expect("new project"),
            Change::Open => drop(host.app.open_project(&new).expect("open project")),
            Change::SaveAs => drop(host.app.save_project_as(&new).expect("save as")),
            Change::Close => {
                drop(host);
                if let Some(gate) = gate {
                    gate.open();
                }
                wait_until_unchanged(old_dir, &old_files, &what);
                continue;
            }
        }
        let new_files = snapshot(new_dir);
        if let Some(gate) = gate {
            gate.open();
        }
        if change == Change::SaveAs {
            host.render_until(&what, |app| app.mode_status.contains("was discarded"));
        }
        for _ in 0..3 {
            host.render();
        }
        // A worker that is still going clears its own folder when it stops.
        wait_until_unchanged(old_dir, &old_files, &what);
        assert_eq!(snapshot(new_dir), new_files, "{what}");
        assert_eq!(host.artifacts(), 0, "{what}");
        let db = &host.app.workspace.context.doc.db;
        let manifest = "game://bundles/arena/bundle_manifest.json";
        assert!(db.get_by_uri(manifest).is_none(), "{what}");
    }
}

#[test]
fn a_new_project_mid_run_leaves_no_files_behind() {
    check_change(Change::New);
}

#[test]
fn opening_another_project_mid_run_leaves_no_files_behind() {
    check_change(Change::Open);
}

#[test]
fn saving_as_another_project_mid_run_leaves_no_files_behind() {
    check_change(Change::SaveAs);
}

#[test]
fn closing_studio_mid_run_leaves_no_files_behind() {
    check_change(Change::Close);
}

#[test]
fn a_cancelled_run_publishes_nothing() {
    let dir = Scratch::new("cancel");
    let project = dir.project("demo");
    let folder = project.parent().unwrap();
    let mut host = Host::with_project(&project);
    let before = snapshot(folder);
    let assets = host.app.workspace.context.doc.db.asset_count();
    let cancelled = |app: &DesktopStudioApp| app.mode_status.starts_with("Cancelled live run ");

    // Before it starts. The run next to it is not affected by the clean-up.
    let gate = Gate::close(&mut host.app);
    let queued = host.start_bundle("queued 600");
    let other = host.start_bundle("other 30");
    assert!(host.cancel(queued), "{}", host.app.mode_status);
    host.render();
    assert!(cancelled(&host.app), "{}", host.app.mode_status);
    assert!(host.cancel(other), "{}", host.app.mode_status);
    host.render();
    assert_eq!(snapshot(folder), before, "both folders are gone");
    gate.open();

    // While it runs. A run that finishes before the click is published, so try
    // again under another name.
    host.app.bg_pool.set_max_concurrent(4);
    let mut published = 0;
    let name = loop {
        assert!(published < 20, "every run finished before its cancel");
        let name = format!("running{published}");
        let job = host.start_bundle(&format!("{name} 600"));
        host.wait_until_running(job);
        if host.cancel(job) {
            break name;
        }
        published += 1;
        let expected = published * BUNDLE_FILES;
        host.render_until("a run that was too fast", |app| {
            app.artifact_index().expect("index").len() == expected
        });
    };
    host.render_until("the cancel", cancelled);
    assert!(
        host.app.mode_status.ends_with(&name),
        "{}",
        host.app.mode_status
    );
    assert_eq!(host.artifacts(), published * BUNDLE_FILES);
    let live = folder.join("demo_artifacts/live/game");
    let left = fs::read_dir(&live).map_or(0, Iterator::count);
    assert_eq!(left, published, "only published runs have a folder");
    if published == 0 {
        assert_eq!(snapshot(folder), before);
        assert_eq!(host.app.workspace.context.doc.db.asset_count(), assets);
    }

    // The name can be used again.
    host.start_bundle(&format!("{name} 30"));
    host.render_until("the rerun", |app| {
        app.artifact_index().expect("index").len() == (published + 1) * BUNDLE_FILES
    });
}

#[test]
fn the_run_button_returns_at_once_and_the_panel_shows_the_result() {
    let dir = Scratch::new("button");
    let mut host = Host::with_project(&dir.project("demo"));
    host.panel(JobsPanelAction::Toggle);
    let gate = Gate::close(&mut host.app);
    host.app
        .execute_mode_ui_action(ModeUiAction::RunOnDocument)
        .expect("run on document");
    let job = host.started();
    host.render();
    let row = host.app.jobs_panel.job(job).expect("job row");
    assert_eq!(row.status, JobStatus::Running);
    assert!(row.is_cancellable());
    assert!(host.app.jobs_panel.artifacts().is_empty());

    gate.open();
    // As soon as the panel says the job is done, its artifacts are listed.
    host.render_until("the run", |app| {
        app.jobs_panel.job(job).expect("job row").status == JobStatus::Completed
    });
    assert!(host.artifacts() > 0);
    assert_eq!(host.app.jobs_panel.artifacts().len(), host.artifacts());
    assert!(
        host.app.mode_status.starts_with("Live game bundle level: "),
        "{}",
        host.app.mode_status
    );
}

#[test]
fn a_failed_run_is_reported_and_leaves_nothing() {
    let dir = Scratch::new("fail");
    let project = dir.project("demo");
    let mut host = Host::with_project(&project);
    // US survey feet: accepted by the adapter and refused by the bridge.
    let feet = dir.dem("EPSG:2927");
    let before = snapshot(project.parent().unwrap());
    host.start_terrain(&feet);
    host.render_until("the failure", |app| {
        app.mode_status
            .starts_with("Live run geo/ridge failed: bridge execution failed: ")
    });
    assert_eq!(snapshot(project.parent().unwrap()), before);
    assert_eq!(host.artifacts(), 0);
}
