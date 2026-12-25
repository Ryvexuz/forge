//! S05 (Node 5.1, progress idea #16): one 1024x1024 hero PNG, watched on disk, edited on
//! disk and in Image Studio, must visibly reach BOTH the DCC viewports (rasterized hero
//! preview and the live path-traced viewport) and the Game Preview through the single
//! Studio document `AssetDb`. Decodes are reused from `DerivedCache` after a restart and
//! a corrupt PNG never replaces the last good render.
use std::path::{Path, PathBuf};

use asset_db::{CacheHitStatus, DerivedCache, sha256_hex};
use desktop_studio::{
    DesktopStudioApp as App,
    asset_live_sync::{CACHE_DIR, png_decode_key},
    modes_ui::ModeUiAction::*,
    studio_shell::StudioId,
};
use editor_shell::viewport_state::ViewportAovMode;

const HERO: &str = "textures://hero/painted_albedo.png";
const WATCHED: &str = "studio://watched/textures/hero/painted_albedo.png";
const SIZE: u32 = 1024;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bs-s05-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes a 1024x1024 RGBA8 PNG whose colours come from `shade(x, y)`.
fn write_png(path: &Path, shade: impl Fn(u32, u32) -> [u8; 4]) -> String {
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            rgba.extend_from_slice(&shade(x, y));
        }
    }
    let png = mediaio::export_rgba_png_bytes(SIZE, SIZE, &rgba).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, &png).unwrap();
    sha256_hex(&png)
}

fn warm_gradient(x: u32, y: u32) -> [u8; 4] {
    [220, (x / 4) as u8, (y / 8) as u8, 255]
}

fn cool_checker(x: u32, y: u32) -> [u8; 4] {
    if ((x / 128) + (y / 128)).is_multiple_of(2) {
        [20, 70, 230, 255]
    } else {
        [30, 210, 90, 255]
    }
}

fn pixels(app: &App, x: usize, y: usize, w: usize, h: usize) -> Vec<u32> {
    let fb = app.framebuffer();
    (y..y + h)
        .flat_map(|row| {
            let offset = row * fb.width() + x;
            fb.pixels()[offset..offset + w].iter().copied()
        })
        .collect()
}

fn differences(a: &[u32], b: &[u32]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(l, r)| l != r).count()
}

/// The two Studio consumers of the hero texture plus the live path-traced DCC viewport.
#[derive(Clone)]
struct Views {
    game: Vec<u32>,
    dcc: Vec<u32>,
    live: Vec<u8>,
}

fn views(app: &mut App) -> Views {
    app.select_studio(StudioId::ImageTexture);
    app.step_and_render().unwrap();
    let preview = app.game_preview().expect("game preview");
    assert!(preview.enabled());
    assert_eq!(preview.error(), None, "Game Preview lost its material");
    let token = preview
        .material()
        .expect("submitted runner material")
        .clone();
    let source = app.workspace.context.doc.db.get_by_uri(HERO).unwrap();
    assert_eq!(
        token.revision().version,
        source.version,
        "Game Preview is stale"
    );
    let game = pixels(app, 485, 200, 640, 360);
    app.select_studio(StudioId::Dcc);
    app.step_and_render().unwrap();
    assert_eq!(app.workspace.interactive.paint.dcc_preview_error(), None);
    let dcc = pixels(app, 660, 230, 290, 300);
    app.select_studio(StudioId::ImageTexture);
    let mut inspector = app.viewport_inspector.clone();
    inspector.aov_mode = ViewportAovMode::Albedo;
    inspector.accum_dirty = true;
    inspector.accum.accumulated_spp = 0;
    let engine = app.live_viewport.as_mut().expect("live DCC viewport");
    let (_, _, live) = engine.render_step(&mut inspector, 128, 96).unwrap();
    Views {
        game,
        dcc,
        live: live.to_vec(),
    }
}

fn assert_visible_change(before: &Views, after: &Views, what: &str) {
    let game = differences(&before.game, &after.game);
    let dcc = differences(&before.dcc, &after.dcc);
    println!("{what}: game_changed={game} dcc_changed={dcc}");
    assert!(game > 0, "{what}: Game Preview pixels did not change");
    assert!(dcc > 0, "{what}: DCC viewport pixels did not change");
}

fn studio() -> App {
    let mut app = App::new();
    println!("ADAPTER={}", app.gpu_adapter_name());
    app.paused = true;
    app.hero_anim_playing = false;
    app.use_gpu_two_pass = false;
    app.camera_zoom = 0.65;
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(ImageToggleGamePreview).unwrap();
    app.select_studio(StudioId::ImageTexture);
    app.ensure_live_viewport().expect("live DCC viewport");
    app
}

fn last_report(app: &App) -> desktop_studio::asset_live_sync::WatchedPngReport {
    app.watched_png_status()
        .and_then(|s| s.last_applied.clone())
        .expect("an applied PNG")
}

#[test]
fn s05_hero_png_live_sync_reaches_dcc_and_game_preview() {
    let base = temp_dir("live");
    let assets = base.join("assets");
    let hero_png = assets.join("textures/hero/painted_albedo.png");
    let cache_root = assets.join(CACHE_DIR);
    let sha_a = write_png(&hero_png, warm_gradient);

    let mut app = studio();
    let before_sync = views(&mut app);
    let applied = app
        .enable_unified_asset_sync(&assets, &cache_root)
        .expect("unified sync");
    assert_eq!(applied, 1);
    // Single source of truth: the watched file lives in the Studio document itself.
    let watched = app.workspace.context.doc.db.get_by_uri(WATCHED).unwrap();
    assert_eq!(sha256_hex(&watched.payload), sha_a);
    let report = last_report(&app);
    assert_eq!((report.width, report.height), (SIZE, SIZE));
    assert_eq!(report.cache, CacheHitStatus::MissComputed);
    assert!(report.viewport_reloaded);
    let v1 = report.hero_version.expect("hero revision");
    assert_eq!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(HERO)
            .unwrap()
            .version,
        v1
    );
    let a = views(&mut app);
    assert_visible_change(&before_sync, &a, "initial disk PNG");
    assert_ne!(
        before_sync.live, a.live,
        "live DCC viewport ignored the PNG"
    );

    // 1. Edit the PNG on disk.
    let sha_b = write_png(&hero_png, cool_checker);
    assert_ne!(sha_a, sha_b);
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    let report = last_report(&app);
    assert_eq!(report.sha256, sha_b);
    assert_eq!(report.cache, CacheHitStatus::MissComputed);
    assert_eq!(report.hero_version, Some(v1 + 1));
    let b = views(&mut app);
    assert_visible_change(&a, &b, "disk edit");
    assert_ne!(a.live, b.live, "live DCC viewport ignored the disk edit");
    // The retired revision's derived decode was invalidated; the new one is cached.
    let cache_dir = cache_root.join("derived_cache");
    {
        let cache = DerivedCache::open(&cache_dir).unwrap();
        assert!(
            cache
                .get_entry(&png_decode_key(&sha_a).unwrap())
                .unwrap()
                .is_none()
        );
        assert!(
            cache
                .get_entry(&png_decode_key(&sha_b).unwrap())
                .unwrap()
                .is_some()
        );
    }

    // 2. Edit the same hero in Image Studio.
    app.execute_mode_ui_action(ImageCycleColor).unwrap();
    app.execute_mode_ui_action(ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    app.handle_event(desktop_studio::win32_host::HostEvent::ViewportPointerUp)
        .unwrap();
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(HERO)
            .unwrap()
            .version
            > v1 + 1
    );
    let c = views(&mut app);
    assert_visible_change(&b, &c, "Image Studio paint");

    // 3. A corrupt PNG keeps the last good render everywhere.
    let good = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(HERO)
        .unwrap()
        .clone();
    let mut corrupt = std::fs::read(&hero_png).unwrap();
    corrupt.truncate(corrupt.len() / 3);
    std::fs::write(&hero_png, &corrupt).unwrap();
    assert_eq!(app.poll_asset_watcher().unwrap(), 0);
    let status = app.watched_png_status().unwrap().clone();
    assert_eq!(status.rejected, 1);
    let (uri, reason) = status.last_rejected.expect("rejection recorded");
    assert_eq!(uri, WATCHED);
    println!("corrupt PNG rejected: {reason}");
    assert!(app.mode_status.contains("Kept last good texture"));
    assert_eq!(
        app.workspace.context.doc.db.get_by_uri(HERO).unwrap(),
        &good
    );
    let d = views(&mut app);
    assert_eq!(
        differences(&c.game, &d.game),
        0,
        "corrupt PNG changed the Game Preview"
    );
    assert_eq!(
        differences(&c.dcc, &d.dcc),
        0,
        "corrupt PNG changed the DCC viewport"
    );
    assert_eq!(c.live, d.live, "corrupt PNG changed the live DCC viewport");

    // 4. Repair the file; the hero follows the disk again.
    assert_eq!(write_png(&hero_png, cool_checker), sha_b);
    assert_eq!(app.poll_asset_watcher().unwrap(), 1);
    let repaired = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(HERO)
        .unwrap()
        .clone();
    assert_eq!(repaired.version, good.version + 1);
    let e = views(&mut app);
    assert_visible_change(&d, &e, "repaired PNG");
    drop(app);

    // 5. Restart: the persisted mirror reloads and the decode is a warm DerivedCache hit.
    let mut restarted = studio();
    assert_eq!(
        restarted
            .enable_unified_asset_sync(&assets, &cache_root)
            .unwrap(),
        1
    );
    let report = last_report(&restarted);
    assert_eq!(report.sha256, sha_b);
    assert_eq!(
        report.cache,
        CacheHitStatus::Hit,
        "expected a warm DerivedCache hit"
    );
    let hero = restarted.workspace.context.doc.db.get_by_uri(HERO).unwrap();
    assert_eq!(hero.payload, repaired.payload);
    let warm = views(&mut restarted);
    assert_eq!(
        warm.live, e.live,
        "restart rendered a different live viewport"
    );
    let sync = restarted.asset_sync.as_ref().unwrap();
    assert!(sync.unified);
    assert_eq!(
        sync.db.get_by_uri(WATCHED).map(|r| sha256_hex(&r.payload)),
        Some(sha_b)
    );
    assert!(sync.derived_cache.stats().hit_count >= 1);

    let _ = std::fs::remove_dir_all(&base);
}

/// Every path under `root` (sorted), to prove a refused attach wrote nothing.
#[cfg(unix)]
fn tree(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                stack.push(path.clone());
            }
            out.push(path);
        }
    }
    out.sort();
    out
}

#[cfg(unix)]
#[test]
fn s05_symlinked_assets_and_cache_dirs_are_refused_without_writes() {
    use desktop_studio::asset_live_sync::AUTO_ASSETS_DIR;
    use std::os::unix::fs::symlink;

    let base = temp_dir("symlink");
    // The symlink target sits outside every watched folder and must stay untouched.
    let outside = base.join("outside");
    write_png(&outside.join("painted_albedo.png"), warm_gradient);
    let untouched = tree(&outside);
    let mut app = App::new();

    // 1. Auto-detected `./.broadsword-assets` that is a symlink.
    let cwd = base.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    symlink(&outside, cwd.join(AUTO_ASSETS_DIR)).unwrap();
    let err = app.attach_assets_dir_in(None, &cwd).unwrap_err();
    assert!(err.contains("symlink"), "{err}");

    // 2. Explicit `--assets` that is a symlink.
    let explicit = base.join("explicit-link");
    symlink(&outside, &explicit).unwrap();
    let err = app
        .attach_assets_dir_in(Some(&explicit), &base)
        .unwrap_err();
    assert!(err.contains("symlink"), "{err}");

    // 3. A real assets folder whose existing `.cache` is a symlink.
    let real = base.join("real");
    std::fs::create_dir_all(&real).unwrap();
    symlink(&outside, real.join(CACHE_DIR)).unwrap();
    let err = app.attach_assets_dir_in(Some(&real), &base).unwrap_err();
    assert!(err.contains("symlink"), "{err}");
    let err = app
        .enable_unified_asset_sync(&real, &real.join(CACHE_DIR))
        .unwrap_err();
    assert!(err.contains("symlink"), "{err}");

    assert_eq!(
        tree(&outside),
        untouched,
        "a refused attach wrote through a symlink"
    );
    assert!(app.watched_png_status().is_none());
    assert!(app.workspace.context.doc.db.get_by_uri(WATCHED).is_none());

    // The same real folder attaches once its `.cache` is a real directory.
    std::fs::remove_file(real.join(CACHE_DIR)).unwrap();
    assert_eq!(
        app.attach_assets_dir_in(Some(&real), &base).unwrap(),
        Some(real.clone())
    );
    assert!(
        std::fs::symlink_metadata(real.join(CACHE_DIR))
            .unwrap()
            .is_dir()
    );
    let _ = std::fs::remove_dir_all(&base);
}
