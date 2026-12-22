//! One Image Studio material must reach two different submitted viewports.
use desktop_studio::{DesktopStudioApp as App, modes_ui::ModeUiAction::*, studio_shell::StudioId};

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
    a.iter()
        .zip(b)
        .filter(|(left, right)| left != right)
        .count()
}

fn author() -> App {
    let mut app = App::new();
    println!("ADAPTER={}", app.gpu_adapter_name());
    app.paused = true;
    app.hero_anim_playing = false;
    app.use_gpu_two_pass = false;
    app.camera_zoom = 0.65;
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(ImageApplyProcGraph).unwrap();
    app.execute_mode_ui_action(ImageCycleColor).unwrap();
    app
}

#[test]
fn game_button_displays_painted_runner_while_image_tools_remain_active() {
    let mut app = author();
    // Keep this independent of the new control's declaration.
    assert!(
        app.click_mode_ui(260, 282).unwrap(),
        "missing Image Studio game button"
    );
    app.step_and_render().unwrap();
    let a = pixels(&app, 485, 200, 640, 360);
    let first = pixels(&app, 773, 380, 64, 42);
    let crystal = pixels(&app, 785, 280, 40, 96);
    app.execute_mode_ui_action(ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    app.step_and_render().unwrap();
    let b = pixels(&app, 485, 200, 640, 360);
    let player = differences(&first, &pixels(&app, 773, 380, 64, 42));
    println!(
        "game changed pixels total={} player={player}",
        differences(&a, &b)
    );
    assert!(player > 0, "paint did not reach the visible runner");
    assert_eq!(differences(&a, &b), player);
    assert_eq!(differences(&crystal, &pixels(&app, 785, 280, 40, 96)), 0);
    app.execute_mode_ui_action(ImageUndo).unwrap();
    app.step_and_render().unwrap();
    assert_eq!(differences(&a, &pixels(&app, 485, 200, 640, 360)), 0);
}

use asset_db::{AssetKind, sha256_hex};
use desktop_studio::{
    modes_ui::{IMG_GAME_PREVIEW_BTN, hit_test_mode_ui},
    win32_host::HostEvent,
};
use game_runtime::play::PlayableGame;
use std::sync::Arc;

#[path = "material_continuity/fixture.rs"]
#[allow(dead_code)]
mod fixture;

fn activate(app: &mut App) {
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    app.select_studio(StudioId::ImageTexture);
    let btn = IMG_GAME_PREVIEW_BTN;
    let (x, y) = (btn.x + btn.w / 2, btn.y + btn.h / 2);
    assert_eq!(
        hit_test_mode_ui(StudioId::ImageTexture, x, y, false),
        Some(ImageToggleGamePreview)
    );
    assert_eq!(hit_test_mode_ui(StudioId::ImageTexture, x, y, true), None);
    app.handle_event(HostEvent::ViewportPointerDown {
        x,
        y,
        right_button: false,
        shift: false,
    })
    .unwrap();
    assert!(app.game_preview().unwrap().enabled());
}

struct Frames {
    game: Vec<u32>,
    dcc: Vec<u32>,
    background: Vec<u32>,
}
impl Frames {
    fn compare(&self, other: &Self) {
        assert_eq!(differences(&self.game, &other.game), 0, "runner pixels");
        assert_eq!(differences(&self.dcc, &other.dcc), 0, "DCC pixels");
        assert_eq!(
            differences(&self.background, &other.background),
            0,
            "background"
        );
    }
}

fn capture(app: &App, directory: &std::path::Path, label: &str) {
    let fb = app.framebuffer();
    let rgba = fb
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let [b, g, r, a] = pixel.to_le_bytes();
            [r, g, b, a]
        })
        .collect::<Vec<_>>();
    let png = mediaio::export_rgba_png_bytes(fb.width() as _, fb.height() as _, &rgba).unwrap();
    std::fs::write(directory.join(format!("{label}.png")), png).unwrap();
}

fn submitted(app: &mut App, directory: &std::path::Path, name: &str) -> Frames {
    app.select_studio(StudioId::ImageTexture);
    app.step_and_render().unwrap();
    let source = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(fixture::SOURCE)
        .unwrap()
        .clone();
    let pin = app
        .workspace
        .context
        .doc
        .db
        .source_revision(source.id)
        .unwrap();
    let token = app.game_preview().unwrap().material().unwrap().clone();
    assert_eq!(token.revision(), &pin);
    assert_eq!(token.generation(), app.material_generation);
    let game = pixels(app, 485, 200, 640, 360);
    if matches!(name, "graph" | "paint") {
        capture(app, directory, &format!("{name}_game"));
    }
    app.select_studio(StudioId::Dcc);
    app.step_and_render().unwrap();
    if matches!(name, "graph" | "paint") {
        capture(app, directory, &format!("{name}_dcc"));
    }
    let dcc = pixels(app, 660, 230, 290, 300);
    let background = pixels(app, 394, 220, 32, 32);
    let decoded = fixture::export(app, &directory.join(format!("{name}.glb"))).unwrap();
    fixture::compare(&source.payload, &decoded).unwrap();
    fixture::compare(&source.payload, fixture::canvas(app)).unwrap();
    for uri in ["dcc://hero/albedo_preview", "dcc://hero/character_rig.glb"] {
        let derived = app.workspace.context.doc.db.get_by_uri(uri).unwrap();
        assert_eq!(derived.metadata["source_uri"], pin.uri);
        assert_eq!(derived.metadata["source_id"], pin.id.0.to_string());
        assert_eq!(
            derived.metadata["source_generation"],
            token.generation().to_string()
        );
        assert_eq!(derived.metadata["source_version"], pin.version.to_string());
        assert_eq!(derived.metadata["source_sha256"], pin.payload_sha256);
        assert_eq!(
            derived.metadata["source_manifest_sha256"],
            pin.manifest_sha256
        );
        if uri.ends_with("preview") {
            fixture::compare(&source.payload, &derived.payload).unwrap();
        }
    }
    app.select_studio(StudioId::ImageTexture);
    let digest = |pixels: &[u32]| {
        sha256_hex(
            &pixels
                .iter()
                .flat_map(|p| p.to_le_bytes())
                .collect::<Vec<_>>(),
        )
    };
    println!(
        "{name} generation={} id={} v={} texture={} game={} dcc={} glb={}",
        token.generation(),
        pin.id.0,
        pin.version,
        pin.payload_sha256,
        digest(&game),
        digest(&dcc),
        sha256_hex(&decoded)
    );
    Frames {
        game,
        dcc,
        background,
    }
}

#[test]
fn submitted_frames_source_and_glb_agree_through_edits_and_reload() {
    let mut app = author();
    activate(&mut app);
    let dir = fixture::scratch();
    let other = app.workspace.context.doc.db.upsert(
        "textures://independent",
        AssetKind::Texture,
        vec![1, 2, 3, 255],
        Default::default(),
    );
    let untouched = app.workspace.context.doc.db.get(other).unwrap().clone();
    let graph = submitted(&mut app, &dir, "graph");
    app.execute_mode_ui_action(ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let painted = submitted(&mut app, &dir, "paint");
    let delta = differences(&graph.dcc, &painted.dcc);
    println!(
        "changed dcc={delta} game={}",
        differences(&graph.game, &painted.game)
    );
    assert!(delta > 0);
    assert_ne!(differences(&graph.game, &painted.game), 0);
    assert_eq!(differences(&graph.background, &painted.background), 0);
    let project = dir.join("saved.bssession");
    app.save_session_to_path(&project).unwrap();
    let mut delayed = PlayableGame::new();
    let earlier = delayed
        .prepare_runner_material(&mut app.workspace.context.doc, app.material_generation)
        .unwrap();
    let old = app.game_preview().unwrap().material().unwrap().clone();
    app.execute_mode_ui_action(ImageUndo).unwrap();
    graph.compare(&submitted(&mut app, &dir, "undo"));
    app.execute_mode_ui_action(ImageRedo).unwrap();
    painted.compare(&submitted(&mut app, &dir, "redo"));
    app.execute_mode_ui_action(ImageCycleColor).unwrap();
    app.execute_mode_ui_action(ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let later = submitted(&mut app, &dir, "later");
    assert_ne!(differences(&later.dcc, &painted.dcc), 0);
    assert_ne!(differences(&later.game, &painted.game), 0);
    app.load_session_from_path(&project).unwrap();
    assert_eq!(app.material_generation, 1);
    assert!(app.game_preview().unwrap().material().is_none());
    let mut untouched_frame = vec![97; 640 * 360 * 4];
    assert!(
        delayed
            .render_prepared(
                &mut app.workspace.context.doc,
                app.material_generation,
                &earlier,
                &mut untouched_frame,
                640,
                360
            )
            .is_err()
    );
    assert!(untouched_frame.iter().all(|&v| v == 97));
    painted.compare(&submitted(&mut app, &dir, "restored"));
    let new = app.game_preview().unwrap().material().unwrap();
    assert_eq!(old.revision(), new.revision());
    assert!(!Arc::ptr_eq(&old, new));
    app.execute_mode_ui_action(ImageCycleColor).unwrap();
    app.execute_mode_ui_action(ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    later.compare(&submitted(&mut app, &dir, "second"));
    app.execute_mode_ui_action(ImageUndo).unwrap();
    painted.compare(&submitted(&mut app, &dir, "second_undo"));
    assert_eq!(app.workspace.context.doc.db.get(other), Some(&untouched));
    app.select_studio(StudioId::Dcc);
    app.cycle_sun_angle();
    let noon = submitted(&mut app, &dir, "noon");
    assert_ne!(differences(&painted.dcc, &noon.dcc), 0);
    let sunny = dir.join("noon.bssession");
    app.save_session_to_path(&sunny).unwrap();
    app.cycle_sun_angle();
    app.load_session_from_path(&sunny).unwrap();
    assert_eq!(app.sun_angle_idx, 1);
    noon.compare(&submitted(&mut app, &dir, "noon_restored"));
    drop(app);
    let mut fresh = App::new();
    fresh.paused = true;
    fresh.camera_zoom = 0.65;
    fresh.use_gpu_two_pass = false;
    fresh.load_session_from_path(&project).unwrap();
    activate(&mut fresh);
    painted.compare(&submitted(&mut fresh, &dir, "fresh"));
    drop(fresh);
    let mut fresh = App::new();
    fresh.paused = true;
    fresh.camera_zoom = 0.65;
    fresh.use_gpu_two_pass = false;
    fresh.load_session_from_path(&sunny).unwrap();
    activate(&mut fresh);
    noon.compare(&submitted(&mut fresh, &dir, "fresh_noon"));
}

#[test]
fn bad_input_blocks_runner_until_valid_or_explicitly_rebound() {
    let mut app = author();
    activate(&mut app);
    app.step_and_render().unwrap();
    let source = app
        .workspace
        .context
        .doc
        .db
        .get_by_uri(fixture::SOURCE)
        .unwrap()
        .clone();
    let valid = pixels(&app, 485, 200, 640, 360);
    let bad = |app: &mut App| {
        app.step_and_render().unwrap();
        let preview = app.game_preview().unwrap();
        assert!(preview.material().is_none());
        assert!(preview.error().is_some());
        assert!(
            app.workspace
                .interactive
                .paint
                .dcc_preview_error()
                .is_some()
        );
        assert_ne!(differences(&valid, &pixels(app, 485, 200, 640, 360)), 0);
    };
    let mut reshape = source.metadata.clone();
    reshape.insert("width".into(), "128".into());
    reshape.insert("height".into(), "32".into());
    app.workspace.context.doc.db.upsert(
        fixture::SOURCE,
        source.kind,
        source.payload.to_vec(),
        reshape,
    );
    bad(&mut app);
    app.workspace.context.doc.db.upsert(
        fixture::SOURCE,
        source.kind,
        source.payload[4..].to_vec(),
        source.metadata.clone(),
    );
    bad(&mut app);
    app.workspace
        .context
        .doc
        .db
        .remove_by_uri(fixture::SOURCE)
        .unwrap();
    bad(&mut app);
    let new_id = app.workspace.context.doc.db.upsert(
        fixture::SOURCE,
        source.kind,
        source.payload.to_vec(),
        source.metadata.clone(),
    );
    assert_ne!(source.id, new_id);
    bad(&mut app);
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    app.select_studio(StudioId::ImageTexture);
    app.step_and_render().unwrap();
    assert_eq!(app.material_generation, 1);
    let preview = app.game_preview().unwrap();
    assert!(preview.error().is_none());
    assert_eq!(preview.material().unwrap().revision().id, new_id);
    assert_eq!(differences(&valid, &pixels(&app, 485, 200, 640, 360)), 0);
}

#[test]
fn simulation_runs_only_while_visible_and_keeps_authored_playtest_separate() {
    let mut app = author();
    activate(&mut app);
    app.paused = false;
    app.step_and_render().unwrap();
    let time = |app: &App| app.game_preview().unwrap().elapsed_secs();
    let step = 1.0 / 60.;
    assert_eq!(time(&app), step);
    app.select_studio(StudioId::Dcc);
    app.step_and_render().unwrap();
    assert_eq!(time(&app), step);
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(ImageToggleGamePreview).unwrap();
    app.step_and_render().unwrap();
    assert_eq!(time(&app), step);
    app.execute_mode_ui_action(ImageToggleGamePreview).unwrap();
    app.step_and_render().unwrap();
    assert_eq!(time(&app), 2. * step);
    assert!(app.toggle_playtest());
    app.step_and_render().unwrap();
    assert_eq!(time(&app), 2. * step);
    assert!(app.playtest.is_some());
    assert!(!app.toggle_playtest());
    app.step_and_render().unwrap();
    assert_eq!(time(&app), 3. * step);
    app.execute_mode_ui_action(ImageApplyToHero3d).unwrap();
    assert!(!app.game_preview().unwrap().enabled());
    assert!(app.hero_mesh_active);
}
