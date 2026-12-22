//! Passing controls for the material_continuity acceptance example.
#[path = "material_continuity/fixture.rs"]
mod fixture;

#[test]
fn explicit_preview_refresh_uses_the_new_source() {
    let (source, _, refreshed) = fixture::preview();
    fixture::compare(&source, &refreshed).unwrap();
}

#[test]
fn committed_paint_updates_the_preview_without_a_second_preset() {
    let (source, automatic, _) = fixture::preview();
    fixture::compare(&source, &automatic).unwrap();
}

#[test]
fn graph_paint_undo_redo_and_unchanged_glb_agree() {
    let dir = fixture::scratch();
    let mut app = desktop_studio::DesktopStudioApp::new();
    let (_, painted) = fixture::author(&mut app, &dir);
    let mut decoded = fixture::export(&mut app, &dir.join("redo.glb")).unwrap();
    fixture::compare(&painted, &decoded).unwrap();

    // A single changed alpha bit must be visible to the comparison.
    decoded[3] ^= 1;
    assert!(fixture::compare(&painted, &decoded).is_err());
}

use desktop_studio::{DesktopStudioApp as App, StudioSessionData, modes_ui::ModeUiAction::*};
use std::fs;

#[test]
fn material_roundtrip_restores_graph_layer_and_verified_source_over_later_edits() {
    let dir = fixture::scratch();
    let mut app = App::new();
    let (graph, painted) = fixture::author(&mut app, &dir);
    let graph_file = dir.join("graph.bssession");
    let paint_file = dir.join("painted.bssession");
    assert_ne!(
        fs::read(&graph_file).unwrap(),
        fs::read(&paint_file).unwrap()
    );
    let brush = app.workspace.interactive.paint.brush_color;
    drop(app);
    let mut fresh = App::new();
    fresh.paused = true;
    let loaded = fresh.load_session_from_path(&paint_file).unwrap();
    assert!(!loaded.is_settings_only());
    assert_eq!(fresh.material_generation, 1);
    assert_eq!(
        fresh.workspace.context.selected_uri.as_deref(),
        Some(fixture::SOURCE)
    );
    assert_eq!(fresh.workspace.interactive.paint.brush_color, brush);
    let source = fresh
        .workspace
        .context
        .doc
        .db
        .get_by_uri(fixture::SOURCE)
        .unwrap()
        .clone();
    assert_eq!(source.version, 2);
    assert_eq!(source.payload.as_slice(), painted);
    assert_eq!(
        fresh.capture_project().unwrap().to_text(),
        fs::read_to_string(&paint_file).unwrap()
    );
    fresh.execute_mode_ui_action(ImageUndo).unwrap();
    fixture::compare(&graph, fixture::canvas(&fresh)).unwrap();
    fresh.execute_mode_ui_action(ImageRedo).unwrap();
    fixture::compare(&painted, fixture::canvas(&fresh)).unwrap();
    fresh
        .execute_mode_ui_action(ImagePaintStart { u: 0.1, v: 0.7 })
        .unwrap();
    assert_ne!(fixture::canvas(&fresh), painted);
    fresh.load_session_from_path(&paint_file).unwrap();
    assert_eq!(fresh.material_generation, 2);
    assert_eq!(fresh.workspace.context.doc.db.get(source.id), Some(&source));
    fixture::compare(
        &painted,
        &fixture::export(&mut fresh, &dir.join("reopened.glb")).unwrap(),
    )
    .unwrap();
    let png = fresh
        .workspace
        .interactive
        .paint
        .export_png_and_publish(&mut fresh.workspace.context.doc.db)
        .unwrap();
    assert_eq!(fresh.workspace.context.doc.db.get(source.id), Some(&source));
    let exported = fresh
        .workspace
        .context
        .doc
        .db
        .get_by_uri("exports://hero/painted_albedo.png")
        .unwrap();
    assert_ne!(exported.id, source.id);
    assert_eq!(exported.payload.as_slice(), png);
    let decoded =
        mediaio::png::decode_png_raw(&png, &mediaio::limits::DecodeLimits::standard_4k()).unwrap();
    fixture::compare(&painted, &decoded.data).unwrap();
}

#[test]
fn invalid_projects_leave_live_state_intact_and_legacy_import_preserves_artwork() {
    let dir = fixture::scratch();
    let mut app = App::new();
    let (_, painted) = fixture::author(&mut app, &dir);
    let path = dir.join("bad.bssession");
    let saved = fs::read_to_string(dir.join("painted.bssession")).unwrap();
    app.execute_mode_ui_action(ImagePaintStart { u: 0.22, v: 0.42 })
        .unwrap();
    app.handle_event(desktop_studio::win32_host::HostEvent::ViewportPointerUp)
        .unwrap();
    let draft = app.capture_project().unwrap();
    assert_ne!(fixture::canvas(&app), painted);
    let (body, _) = saved.rsplit_once("session_sha256=").unwrap();
    for (from, to) in [
        ("id=1\n", "id=0\n"),
        ("version=2\n", "version=1\n"),
        ("64x64/rgba8", "32x32/rgba8"),
        ("tint=eb8c34ff", "tint=eb8c34zz"),
        ("tint=eb8c34ff", "tint=010203ff"),
        ("payload=", "payload=a"),
        ("manifest=", "manifest=b"),
        ("paint=", "paint=ffff010203ff"),
        ("paint=", "paint=0"),
        ("image.gradient", "asset/no.bsg"),
        ("factor=0.45", "factor=0.55"),
        ("material=hero", "material=other"),
    ] {
        let modified = body.replacen(from, to, 1);
        assert_ne!(modified, body, "fixture lacks {from}");
        let digest = asset_db::sha256_hex(modified.as_bytes());
        fs::write(&path, format!("{modified}session_sha256={digest}\n")).unwrap();
        assert!(app.load_session_from_path(&path).is_err(), "accepted {to}");
        assert_eq!(app.material_generation, 0);
        assert_eq!(app.capture_project().unwrap(), draft);
    }
    assert!(StudioSessionData::from_text(body).is_err());
    assert!(StudioSessionData::from_text(&saved.replace("brush=", "brush=0")).is_err());
    fs::write(&path, "BSSESSION 1\nstudio=0\naudio_bpm=152\n").unwrap();
    let legacy = app.load_session_from_path(&path).unwrap();
    assert!(legacy.is_settings_only());
    assert_eq!(app.workspace.interactive.audio.bpm, 152.);
    assert!(app.mode_status.contains("settings only"));
    let mut expected = App::new();
    expected.apply_session(&draft).unwrap();
    fixture::compare(fixture::canvas(&expected), fixture::canvas(&app)).unwrap();
    assert_eq!(
        app.proc_graph.blend_factor(),
        expected.proc_graph.blend_factor()
    );
    assert_eq!(app.material_generation, 0);
}

#[cfg(windows)]
#[test]
fn blocked_project_promotion_preserves_draft_and_last_good_session() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = fixture::scratch();
    let mut app = App::new();
    let (graph, painted) = fixture::author(&mut app, &dir);
    let path = dir.join("graph.bssession");
    let prior = fs::read(&path).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    assert!(app.save_session_to_path(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), prior);
    fixture::compare(&painted, fixture::canvas(&app)).unwrap();
    drop(held);
    let mut reader = App::new();
    reader.load_session_from_path(&path).unwrap();
    fixture::compare(&graph, fixture::canvas(&reader)).unwrap();
    app.save_session_to_path(&path).unwrap();
    reader.load_session_from_path(&path).unwrap();
    fixture::compare(&painted, fixture::canvas(&reader)).unwrap();
}
