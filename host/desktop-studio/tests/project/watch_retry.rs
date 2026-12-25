//! A filesystem change, its durable mirror and consumption by a project have
//! separate failure boundaries. Exercise them with real files and locks.
use crate::scratch;
use foundation::path::Canonical as _;

use std::{collections::BTreeMap, fs, path::PathBuf};

use asset_db::{
    AdvisoryFileLock, AssetDb, AssetKind, CacheHitStatus, DerivedCache, LockPolicy, sha256_hex,
};
use desktop_studio::{
    DesktopStudioApp as App, live_viewport::StudioAssetSync, modes_ui::ModeUiAction,
    studio_shell::StudioId,
};
use editor_shell::viewport_state::ViewportInspectorState;

const WATCHED: &str = "studio://watched/painted_albedo.png";
const HERO: &str = "textures://hero/painted_albedo.png";
const ASSIGN: &str = "graph_new
graph_add image.gradient 0 0
graph_add image.solid 0 40 0.2
graph_add image.blend 80 20 0.5
graph_connect 0 2 a
graph_connect 1 2 b
graph_assign 2 1";

struct Site(PathBuf);

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Site {
    fn new() -> Self {
        let root =
            scratch::create_dir(foundation::native::resolve_scratch_dir(None), "watch-retry");
        fs::create_dir(root.join("assets")).unwrap();
        Self(root.canonical().unwrap())
    }

    fn watch(&self) -> PathBuf {
        self.0.join("assets")
    }
    fn cache(&self) -> PathBuf {
        self.0.join("cache")
    }
    fn store(&self) -> PathBuf {
        self.cache().join("asset_db")
    }
    fn blocker(&self) -> PathBuf {
        self.store().join("store.lock")
    }
    fn open(&self) -> Result<StudioAssetSync, String> {
        StudioAssetSync::open(&self.watch(), &self.cache())
    }

    fn write_png(&self, pixels: &[[u8; 4]]) -> Vec<u8> {
        let png = mediaio::export_rgba_png_bytes(64, 64, pixels.as_flattened()).unwrap();
        let path = self.watch().join("painted_albedo.png");
        let previous = fs::metadata(&path).and_then(|m| m.modified());
        fs::write(&path, &png).unwrap();
        if let Ok(previous) = previous {
            // Equal-size PNGs must be distinguishable even on coarse timestamp filesystems.
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(previous + std::time::Duration::from_secs(2))
                .unwrap();
        }
        png
    }

    fn app(&self) -> App {
        let mut app = App::new_cpu_preview();
        app.paused = true;
        app.select_studio(StudioId::ImageTexture);
        app.run_script_text(&format!("graph_library_dir \"{}\"", self.0.display()))
            .unwrap();
        app
    }

    fn attach(&self, app: &mut App) -> usize {
        app.enable_unified_asset_sync(&self.watch(), &self.cache())
            .unwrap()
    }
}

fn db(app: &App) -> &AssetDb {
    &app.workspace.context.doc.db
}

fn channel_image(channel: u8) -> Vec<[u8; 4]> {
    (0..4096)
        .map(|i| [channel, (i / 64) as u8, (i % 64) as u8, 255])
        .collect()
}

fn assert_assignment(app: &App, expected: &[[u8; 4]]) {
    let source = db(app).get_by_uri(HERO).unwrap();
    assert_eq!(db(app).get(source.id), Some(source));
    assert_eq!(app.workspace.interactive.paint.pixels, expected);
    assert_eq!(source.payload.as_slice(), expected.as_flattened());
    let text = app.capture_project().unwrap().to_text();
    let saved = text
        .lines()
        .find_map(|line| line.strip_prefix("paint="))
        .unwrap();
    assert_eq!(saved.len(), 4096 * 12);
    let (entries, trailing) = saved.as_bytes().as_chunks::<12>();
    assert!(trailing.is_empty());
    assert_eq!(entries.len(), expected.len());
    for (index, chunk) in entries.iter().enumerate() {
        let entry = std::str::from_utf8(chunk).unwrap();
        assert_eq!(usize::from_str_radix(&entry[..4], 16).unwrap(), index);
        assert_eq!(
            u32::from_str_radix(&entry[4..], 16).unwrap().to_be_bytes(),
            expected[index]
        );
    }
}

#[test]
fn absent_mirror_is_empty_but_a_corrupt_commit_must_survive_failed_attach() {
    let site = Site::new();
    let mut sync = site.open().unwrap();
    assert_eq!(sync.db.asset_count(), 0);
    site.write_png(&channel_image(52));
    sync.poll_changes(&mut ViewportInspectorState::default())
        .unwrap();
    drop(sync);
    let manifest = site.store().join("manifest.txt");
    let saved = fs::read(&manifest).unwrap();
    fs::write(&manifest, b"bad manifest\n").unwrap();
    let Err(reason) = site.open() else {
        panic!("opened a corrupt store as empty")
    };
    assert!(reason.contains("asset_db"), "{reason}");
    assert_eq!(fs::read(&manifest).unwrap(), b"bad manifest\n");
    fs::write(&manifest, saved).unwrap();
    assert_eq!(site.open().unwrap().db.asset_count(), 1);
}

#[test]
fn standalone_denied_save_retries_the_same_replacement_and_deletion_once() {
    let site = Site::new();
    let mut sync = site.open().unwrap();
    let mut inspector = ViewportInspectorState::default();
    let first = site.write_png(&channel_image(11));
    let removed = site.watch().join("other.bin");
    fs::write(&removed, b"first").unwrap();
    assert_eq!(sync.poll_changes(&mut inspector).unwrap().len(), 2);
    let before = sync.db.get_by_uri(WATCHED).unwrap().clone();
    let mut pixels = channel_image(99);
    pixels[0] = [42, 12, 67, 255];
    let next = site.write_png(&pixels);
    fs::remove_file(&removed).unwrap();
    fs::create_dir(site.blocker()).unwrap();
    let reason = sync.poll_changes(&mut inspector).unwrap_err();
    assert!(reason.contains("store.lock"), "{reason}");
    assert_eq!(
        sync.watcher.state(WATCHED).unwrap().sha256,
        sha256_hex(&first)
    );
    assert_eq!(sync.db.get(before.id), Some(&before));
    assert_eq!(sync.db.asset_count(), 2);
    assert_eq!(inspector.watcher.reload_count, 2);
    assert_eq!(
        AssetDb::load_from_dir(&site.store())
            .unwrap()
            .get(before.id),
        Some(&before)
    );
    fs::remove_dir(site.blocker()).unwrap();
    assert_eq!(sync.poll_changes(&mut inspector).unwrap().len(), 1);
    assert_eq!(sync.db.asset_count(), 1);
    let after = sync.db.get_by_uri(WATCHED).unwrap();
    assert_eq!(after.payload.as_slice(), next);
    assert_eq!(after.id, before.id);
    assert_eq!(after.version, before.version + 1);
    assert_eq!(site.open().unwrap().db.get(before.id), Some(after));
    assert!(sync.poll_changes(&mut inspector).unwrap().is_empty());
    assert_eq!(inspector.watcher.reload_count, 3);
}

#[test]
fn denied_mirror_save_keeps_document_events_canvas_and_watched_version_together() {
    let site = Site::new();
    let first = channel_image(20);
    site.write_png(&first);
    let mut app = site.app();
    assert_eq!(site.attach(&mut app), 1);
    let hero = db(&app).get_by_uri(HERO).unwrap().clone();
    let watched = db(&app).get_by_uri(WATCHED).unwrap().clone();
    let last = app.watched_png_status().unwrap().clone();
    let sid = app.workspace.context.doc.db.subscribe("retry", None);
    let mut next = channel_image(220);
    next[2] = [0, 128, 56, 255];
    let png = site.write_png(&next);
    fs::create_dir(site.blocker()).unwrap();
    let reason = app.poll_asset_watcher().unwrap_err();
    assert!(reason.contains("store.lock"), "{reason}");
    assert_eq!(db(&app).get(watched.id), Some(&watched));
    assert_eq!(db(&app).get(hero.id), Some(&hero));
    assert_eq!(app.workspace.interactive.paint.pixels, first);
    assert_eq!(app.watched_png_status(), Some(&last));
    assert!(app.workspace.context.doc.db.drain_events(sid).is_empty());
    let mirror = &app.asset_sync.as_ref().unwrap().db;
    assert_eq!(mirror.get_by_uri(WATCHED).unwrap().payload, watched.payload);
    fs::remove_dir(site.blocker()).unwrap();
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    assert_eq!(db(&app).get(watched.id).unwrap().payload.as_slice(), png);
    assert_eq!(
        db(&app).get(watched.id).unwrap().version,
        watched.version + 1
    );
    assert_eq!(db(&app).get(hero.id).unwrap().version, hero.version + 1);
    assert_eq!(app.workspace.interactive.paint.pixels, next);
    let events = app.workspace.context.doc.db.drain_events(sid);
    for id in [watched.id, hero.id] {
        assert_eq!(
            events
                .iter()
                .filter(|e| e.id == id && !e.is_transitive)
                .count(),
            1
        );
    }
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
    assert!(app.workspace.context.doc.db.drain_events(sid).is_empty());
    let disk = site.open().unwrap().db;
    assert_eq!(disk.asset_count(), 1);
    assert_eq!(disk.get_by_uri(WATCHED).unwrap().payload.as_slice(), png);
}

fn lock_decode(app: &mut App) -> AdvisoryFileLock {
    let policy = LockPolicy {
        timeout_ms: 0,
        ..LockPolicy::default()
    };
    let sync = app.asset_sync.as_mut().unwrap();
    let root = sync.derived_cache.root().to_owned();
    sync.derived_cache = DerivedCache::open_with_policy(&root, policy).unwrap();
    AdvisoryFileLock::acquire(root.join("cache.lock"), "decode", policy).unwrap()
}

#[test]
fn a_decode_cache_lock_preserves_only_undelivered_notifications_without_rejecting_the_png() {
    let site = Site::new();
    let mut app = site.app();
    assert_eq!(site.attach(&mut app), 0);
    let lock = lock_decode(&mut app);
    let image = channel_image(110);
    let png = site.write_png(&image);
    // Byte order places one notification on either side of the locked decode.
    fs::write(site.watch().join("a.bin"), b"before").unwrap();
    fs::write(site.watch().join("z.bin"), b"after").unwrap();
    let reason = app.poll_asset_watcher().unwrap_err();
    assert!(reason.contains("cache.lock"), "{reason}");
    assert_eq!(app.watched_png_status().unwrap().rejected, 0);
    assert_eq!(
        db(&app).get_by_uri(WATCHED).unwrap().payload.as_slice(),
        png
    );
    assert!(db(&app).get_by_uri(HERO).is_none());
    assert_eq!(
        AssetDb::load_from_dir(&site.store()).unwrap().asset_count(),
        3
    );
    lock.release().unwrap();
    assert_eq!(app.poll_asset_watcher().unwrap(), 2);
    assert_eq!(app.workspace.interactive.paint.pixels, image);
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
    assert_eq!(app.watched_png_status().unwrap().applied, 1);
    assert_eq!(app.viewport_inspector.watcher.reload_count, 3);

    fs::write(site.watch().join("painted_albedo.png"), b"not PNG").unwrap();
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
    assert_eq!(app.watched_png_status().unwrap().rejected, 1);
    assert_eq!(app.workspace.interactive.paint.pixels, image);
}

#[test]
fn deletion_before_retry_cancels_the_pending_png_only() {
    let site = Site::new();
    let mut app = site.app();
    assert_eq!(site.attach(&mut app), 0);
    let lock = lock_decode(&mut app);
    site.write_png(&channel_image(8));
    fs::write(site.watch().join("z.bin"), b"keep").unwrap();
    assert!(app.poll_asset_watcher().unwrap_err().contains("cache.lock"));
    lock.release().unwrap();
    fs::remove_file(site.watch().join("painted_albedo.png")).unwrap();
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
    assert!(db(&app).get_by_uri(WATCHED).is_none());
    assert!(db(&app).get_by_uri(HERO).is_none());
    assert_eq!(app.watched_png_status().unwrap().applied, 0);
}

#[test]
fn watched_graph_mask_survives_rebase_undo_another_edit_and_cold_open() {
    let site = Site::new();
    let mut app = site.app();
    app.run_script_text(ASSIGN).unwrap();
    let mut image = channel_image(109);
    image[4095] = app.workspace.interactive.paint.pixels[4095];
    site.write_png(&image);
    assert_eq!(site.attach(&mut app), 1);
    assert_assignment(&app, &image);
    app.run_script_text("graph_set 1 value 0.95").unwrap();
    assert_assignment(&app, &image);
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_ne!(app.workspace.interactive.paint.pixels[4095], image[4095]);
    assert!(
        app.capture_project()
            .unwrap()
            .to_text()
            .lines()
            .any(|s| s == "paint=")
    );
    app.execute_mode_ui_action(ModeUiAction::ImageRedo).unwrap();
    assert_assignment(&app, &image);
    let mut second = channel_image(47);
    second[128] = [14, 37, 141, 255];
    site.write_png(&second);
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    assert_assignment(&app, &second);
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_assignment(&app, &image);
    app.execute_mode_ui_action(ModeUiAction::ImageRedo).unwrap();
    let path = site.0.join("watched.bssession");
    app.save_project_as(&path).unwrap();
    drop(app);
    let mut cold = App::new_cpu_preview();
    cold.open_project(&path).unwrap();
    assert_assignment(&cold, &second);
    cold.run_script_text("graph_set 1 value 0.4").unwrap();
    assert_assignment(&cold, &second);
}

#[test]
fn same_path_reload_replays_the_watched_assignment_even_with_an_identical_watched_record() {
    let site = Site::new();
    let mut app = site.app();
    app.run_script_text(ASSIGN).unwrap();
    let path = site.0.join("base.bssession");
    app.save_project_as(&path).unwrap();
    let image = channel_image(91);
    site.write_png(&image);
    assert_eq!(site.attach(&mut app), 1);
    let watched = db(&app).get_by_uri(WATCHED).unwrap().clone();
    app.load_session_from_path(&path).unwrap();
    assert_eq!(db(&app).get(watched.id), Some(&watched));
    assert_ne!(app.workspace.interactive.paint.pixels[0], image[0]);
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    assert_eq!(db(&app).get(watched.id), Some(&watched));
    assert_assignment(&app, &image);
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
}

#[test]
fn fresh_open_replays_over_a_reused_watched_uri_without_replacing_unrelated_records() {
    let site = Site::new();
    let mut app = site.app();
    let path = site.0.join("next.bssession");
    app.run_script_text(ASSIGN).unwrap();
    app.save_project_as(&path).unwrap();
    drop(app);
    let mut app = site.app();
    let image = channel_image(75);
    let png = site.write_png(&image);
    assert_eq!(site.attach(&mut app), 1);
    app.save_project_as(&site.0.join("previous.bssession"))
        .unwrap();
    app.open_project(&path).unwrap();
    let db_mut = &mut app.workspace.context.doc.db;
    let reused = db_mut.upsert(
        WATCHED,
        AssetKind::Texture,
        b"another project".to_vec(),
        BTreeMap::new(),
    );
    let foreign = db_mut.upsert(
        "textures://keep",
        AssetKind::Texture,
        b"keep".to_vec(),
        BTreeMap::new(),
    );
    let keep = db_mut.get(foreign).unwrap().clone();
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    assert_eq!(db(&app).get(reused).unwrap().payload.as_slice(), png);
    assert_eq!(db(&app).get(reused).unwrap().version, 2);
    assert_eq!(db(&app).get(foreign), Some(&keep));
    assert_eq!(
        app.watched_png_status()
            .unwrap()
            .last_applied
            .as_ref()
            .unwrap()
            .cache,
        CacheHitStatus::Hit
    );
    assert_assignment(&app, &image);
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
}

#[test]
fn replacing_the_direct_poll_target_replays_files_without_another_store_commit() {
    let site = Site::new();
    let png = site.write_png(&channel_image(33));
    let mut sync = site.open().unwrap();
    let mut inspector = ViewportInspectorState::default();
    let mut first = AssetDb::new();
    assert_eq!(
        sync.poll_changes_into(Some(&mut first), &mut inspector)
            .unwrap()
            .len(),
        1
    );
    let mut next = AssetDb::new();
    fs::create_dir(site.blocker()).unwrap();
    assert_eq!(
        sync.poll_changes_into(Some(&mut next), &mut inspector)
            .unwrap()
            .len(),
        1
    );
    let watched = next.get_by_uri(WATCHED).unwrap();
    assert_eq!(watched.payload.as_slice(), png);
    assert_eq!(
        next.provenance(watched.id),
        first.provenance(first.get_by_uri(WATCHED).unwrap().id)
    );
    assert!(
        sync.poll_changes_into(Some(&mut next), &mut inspector)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn periodic_frame_reports_failed_save_and_retries_at_the_normal_cadence() {
    let site = Site::new();
    let mut app = site.app();
    app.select_studio(StudioId::Dcc);
    fs::write(site.watch().join("a.bin"), b"first").unwrap();
    assert_eq!(site.attach(&mut app), 1);
    fs::write(site.watch().join("a.bin"), b"replacement").unwrap();
    fs::create_dir(site.blocker()).unwrap();
    app.frame_index = 15;
    app.step_and_render().unwrap();
    assert!(
        app.mode_status.contains("store.lock"),
        "{}",
        app.mode_status
    );
    fs::remove_dir(site.blocker()).unwrap();
    app.step_and_render().unwrap();
    assert_eq!(app.viewport_inspector.watcher.reload_count, 1);
    app.frame_index = 30;
    app.step_and_render().unwrap();
    assert_eq!(app.viewport_inspector.watcher.reload_count, 2);
    assert_eq!(
        db(&app)
            .get_by_uri("studio://watched/a.bin")
            .unwrap()
            .payload
            .as_slice(),
        b"replacement"
    );
}

#[test]
fn cache_damage_is_retryable_even_when_the_watched_bytes_never_change() {
    use asset_db::ProvenanceRecord;
    use desktop_studio::asset_live_sync::png_decode_key;

    let site = Site::new();
    let mut app = site.app();
    assert_eq!(site.attach(&mut app), 0);
    let image = channel_image(60);
    let digest = sha256_hex(&site.write_png(&image));
    let key = png_decode_key(&digest).unwrap();
    let provenance = ProvenanceRecord::new(
        "test",
        "1",
        "bad dimensions",
        vec![digest.clone()],
        BTreeMap::new(),
    );
    app.asset_sync
        .as_mut()
        .unwrap()
        .derived_cache
        .put(key, &[255; 8], provenance)
        .unwrap();
    let error = app.poll_asset_watcher().unwrap_err();
    assert!(error.contains("cached PNG decode"), "{error}");
    assert_eq!(app.watched_png_status().unwrap().rejected, 0);
    assert!(db(&app).get_by_uri(HERO).is_none());
    app.asset_sync
        .as_mut()
        .unwrap()
        .derived_cache
        .invalidate_source(&digest)
        .unwrap();
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    assert_eq!(app.workspace.interactive.paint.pixels, image);
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
}

#[test]
fn an_active_stroke_stays_undoable_when_the_pending_png_is_superseded() {
    use desktop_studio::win32_host::HostEvent;
    let site = Site::new();
    let mut app = site.app();
    app.run_script_text(ASSIGN).unwrap();
    assert_eq!(site.attach(&mut app), 0);
    let base = app.workspace.interactive.paint.pixels.clone();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.0, v: 0.0 })
        .unwrap();
    let stroke = app.workspace.interactive.paint.pixels.clone();
    assert_ne!(base[0], stroke[0]);
    site.write_png(&channel_image(53));
    assert!(app.poll_asset_watcher().unwrap_err().contains("stroke"));
    assert!(app.workspace.interactive.paint.has_pending_commit());
    assert_eq!(app.workspace.interactive.paint.pixels, stroke);
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let latest = channel_image(65);
    site.write_png(&latest);
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    assert_assignment(&app, &latest);
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels, stroke);
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels, base);
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
}

#[test]
fn a_cold_poll_retries_retiring_only_an_absent_watcher_owned_record() {
    let site = Site::new();
    let image = channel_image(24);
    site.write_png(&image);
    let referenced = site.watch().join("referenced.bin");
    fs::write(&referenced, b"retained input").unwrap();
    let mut app = site.app();
    assert_eq!(site.attach(&mut app), 2);
    let mut disk = AssetDb::load_from_dir(&site.store()).unwrap();
    let original = disk.get_by_uri(WATCHED).unwrap().clone();
    let foreign = disk.upsert(
        "studio://watched/unrelated.png",
        AssetKind::Texture,
        original.payload.to_vec(),
        original.metadata.clone(),
    );
    let input = disk
        .get_by_uri("studio://watched/referenced.bin")
        .unwrap()
        .id;
    disk.add_dependency(foreign, input).unwrap();
    disk.save_to_dir(&site.store()).unwrap();
    drop(app);
    fs::remove_file(referenced).unwrap();
    fs::remove_file(site.watch().join("painted_albedo.png")).unwrap();
    let mut sync = site.open().unwrap();
    let mut inspector = ViewportInspectorState::default();
    fs::create_dir(site.blocker()).unwrap();
    let err = sync.poll_changes(&mut inspector).unwrap_err();
    assert!(err.contains("store.lock"), "{err}");
    assert_eq!(sync.db.get(original.id), Some(&original));
    fs::remove_dir(site.blocker()).unwrap();
    assert!(sync.poll_changes(&mut inspector).unwrap().is_empty());
    let reopened = site.open().unwrap();
    for store in [&sync.db, &reopened.db] {
        assert!(store.get_by_uri(WATCHED).is_none());
        assert_eq!(store.get(foreign), disk.get(foreign));
        assert_eq!(store.get(input), disk.get(input));
        assert_eq!(store.dependencies(foreign), [input]);
    }
}

#[test]
fn an_unavailable_watch_root_is_not_an_empty_authoritative_scan() {
    let site = Site::new();
    site.write_png(&channel_image(21));
    let mut sync = site.open().unwrap();
    sync.poll_changes(&mut ViewportInspectorState::default())
        .unwrap();
    let original = sync.db.get_by_uri(WATCHED).unwrap().clone();
    drop(sync);
    fs::rename(site.watch(), site.0.join("detached")).unwrap();
    assert!(site.open().is_err());
    assert!(!site.watch().exists());
    let db = AssetDb::load_from_dir(&site.store()).unwrap();
    assert_eq!(db.get(original.id), Some(&original));
}

#[cfg(unix)]
#[test]
fn a_skipped_symlink_is_not_proof_of_offline_deletion() {
    let site = Site::new();
    let nested = site.watch().join("maps");
    let uri = "studio://watched/maps/a.bin";
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("a.bin"), b"local").unwrap();
    let mut sync = site.open().unwrap();
    let mut inspector = ViewportInspectorState::default();
    sync.poll_changes(&mut inspector).unwrap();
    let original = sync.db.get_by_uri(uri).unwrap().clone();
    drop(sync);
    fs::rename(&nested, site.0.join("kept")).unwrap();
    let outside = site.0.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, &nested).unwrap();
    let mut sync = site.open().unwrap();
    assert!(sync.poll_changes(&mut inspector).unwrap().is_empty());
    assert_eq!(sync.db.get(original.id), Some(&original));
    assert_eq!(site.open().unwrap().db.get(original.id), Some(&original));
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

#[test]
fn old_deletions_do_not_remove_another_projects_records_edges_or_events() {
    use asset_db::ProvenanceRecord;
    const REASSIGNED: &str = "studio://watched/reassigned.bin";
    const REPLACED: &str = "studio://watched/replaced.bin";
    const OWNED: &str = "studio://watched/owned.bin";
    let site = Site::new();
    let mut app = site.app();
    let next = site.0.join("next.bssession");
    app.save_project_as(&next).unwrap();
    for name in ["reassigned.bin", "replaced.bin", "owned.bin", "kept.bin"] {
        fs::write(site.watch().join(name), name).unwrap();
    }
    assert_eq!(site.attach(&mut app), 4);
    app.load_session_from_path(&next).unwrap();
    let doc = &mut app.workspace.context.doc.db;
    // One record keeps the exact bytes but now has an independent owner.
    let reassigned = doc.get_by_uri(REASSIGNED).unwrap().clone();
    let project = ProvenanceRecord::new("project", "1", "import", Vec::new(), BTreeMap::new());
    doc.set_provenance(reassigned.id, project.clone()).unwrap();
    // The other keeps the previous provenance but has different content.
    let record = doc.get_by_uri(REPLACED).unwrap();
    let replaced = doc.upsert(
        REPLACED,
        record.kind,
        b"in project B".to_vec(),
        record.metadata.clone(),
    );
    let replaced = doc.get(replaced).unwrap().clone();
    let owned = doc.get_by_uri(OWNED).unwrap().id;
    let output = doc.upsert(
        "project://asset",
        AssetKind::Generic,
        b"kept".to_vec(),
        BTreeMap::new(),
    );
    doc.add_dependency(output, reassigned.id).unwrap();
    let sid = doc.subscribe("replacement", None);
    for name in ["reassigned.bin", "replaced.bin", "owned.bin"] {
        fs::remove_file(site.watch().join(name)).unwrap();
    }
    fs::write(site.watch().join("incoming.bin"), b"new").unwrap();
    assert_eq!(app.poll_asset_watcher().unwrap(), 2);
    let doc = &mut app.workspace.context.doc.db;
    assert_eq!(doc.get_by_uri(REASSIGNED), Some(&reassigned));
    assert_eq!(doc.provenance(reassigned.id), Some(&project));
    assert_eq!(doc.get_by_uri(REPLACED), Some(&replaced));
    assert_eq!(doc.dependencies(output), [reassigned.id]);
    assert!(doc.get(owned).is_none());
    let incoming = doc.get_by_uri("studio://watched/incoming.bin").unwrap().id;
    let events = doc.drain_events(sid);
    assert_eq!(events.len(), 2);
    assert!(events.iter().any(|e| e.id == owned && !e.is_transitive));
    assert!(events.iter().any(|e| e.id == incoming && !e.is_transitive));
    let mirror = site.open().unwrap().db;
    assert_eq!(mirror.asset_count(), 2);
    for removed in [REASSIGNED, REPLACED, OWNED] {
        assert!(mirror.get_by_uri(removed).is_none());
    }
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
}
