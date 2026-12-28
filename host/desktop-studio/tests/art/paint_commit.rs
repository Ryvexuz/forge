use crate::workspace_bin;

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use desktop_studio::DesktopStudioApp;
use desktop_studio::modes_ui::{IMG_CANVAS_RECT, ModeUiAction};
use desktop_studio::session::recovery::Recovery;
use desktop_studio::studio_shell::StudioId;
use desktop_studio::win32_host::HostEvent;
use window_input::pen::{PenPhase, PenSample, PenTimeSource};

const SOURCE_URI: &str = "textures://hero/painted_albedo.png";

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(0);

struct ScratchDir(PathBuf);

impl Deref for ScratchDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch_dir(label: &str) -> ScratchDir {
    let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = foundation::native::resolve_scratch_dir(None)
        .join(format!("paint-commit-{label}-{pid}-{id}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    ScratchDir(dir)
}

fn image_studio_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.paused = true;
    app.select_studio(StudioId::ImageTexture);
    app
}

fn authored_graph_app() -> DesktopStudioApp {
    let mut app = image_studio_app();
    app.run_script_text(
        "graph_new\ngraph_add image.gradient 0 0\ngraph_add image.solid 0 40 0.2\ngraph_add image.blend 80 20 0.5\ngraph_connect 0 2 a\ngraph_connect 1 2 b\ngraph_assign 2 1",
    )
    .expect("assign authored procedural graph");
    app
}

fn source_version(app: &DesktopStudioApp) -> Option<u64> {
    app.workspace
        .context
        .doc
        .db
        .get_by_uri(SOURCE_URI)
        .map(|rec| rec.version)
}

fn source_payload_matches_canvas(app: &DesktopStudioApp) -> bool {
    let Some(rec) = app.workspace.context.doc.db.get_by_uri(SOURCE_URI) else {
        return false;
    };
    rec.payload.as_slice() == app.workspace.interactive.paint.pixels.as_flattened()
}

fn canvas_point(dx: i32, dy: i32) -> (i32, i32) {
    (IMG_CANVAS_RECT.x + dx, IMG_CANVAS_RECT.y + dy)
}

fn pen_sample(id: u32, phase: PenPhase, pos: (i32, i32), t0_us: u64) -> PenSample {
    PenSample {
        id,
        phase,
        x: pos.0,
        y: pos.1,
        pressure: 0.75,
        tilt_x: 0,
        tilt_y: 0,
        rotation: 0,
        t0_us,
        source: PenTimeSource::Synthetic,
    }
}

#[test]
fn multi_sample_stroke_produces_exactly_one_asset_db_revision() {
    // 1. Direct ModeUiAction sequence ended with ViewportPointerUp.
    let mut app = image_studio_app();
    assert_eq!(source_version(&app), None);
    let observer = app
        .workspace
        .context
        .doc
        .db
        .subscribe("paint-commit-count", None);

    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.2, v: 0.2 })
        .unwrap();
    for step in 1..=8 {
        let t = 0.2 + step as f32 * 0.06;
        app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: t, v: t })
            .unwrap();
        assert_eq!(
            source_version(&app),
            None,
            "mid-stroke drag {step} must not commit to AssetDb"
        );
        assert!(app.workspace.interactive.paint.has_pending_commit());
    }
    assert!(
        app.workspace
            .context
            .doc
            .db
            .drain_events(observer)
            .is_empty(),
        "no AssetDb events should fire during an active stroke"
    );

    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert!(!app.workspace.interactive.paint.has_pending_commit());
    assert_eq!(source_version(&app), Some(1));
    assert!(source_payload_matches_canvas(&app));
    let events: Vec<_> = app
        .workspace
        .context
        .doc
        .db
        .drain_events(observer)
        .into_iter()
        .filter(|e| e.uri == SOURCE_URI)
        .collect();
    assert_eq!(events.len(), 1, "expected exactly one AssetDb source event");

    // 2. Pen input sequence (Down -> multiple Moves -> Up) also commits once.
    let mut pen_app = image_studio_app();
    let pen_obs = pen_app
        .workspace
        .context
        .doc
        .db
        .subscribe("pen-commit-count", None);
    pen_app
        .handle_event(HostEvent::Pen(pen_sample(
            1,
            PenPhase::Down,
            canvas_point(30, 30),
            1_000,
        )))
        .unwrap();
    for i in 1..=5 {
        pen_app
            .handle_event(HostEvent::Pen(pen_sample(
                1,
                PenPhase::Move,
                canvas_point(30 + i * 8, 30 + i * 6),
                1_000 + i as u64 * 1_000,
            )))
            .unwrap();
        assert_eq!(source_version(&pen_app), None);
    }
    pen_app
        .handle_event(HostEvent::Pen(pen_sample(
            1,
            PenPhase::Up,
            canvas_point(70, 60),
            7_000,
        )))
        .unwrap();
    assert_eq!(source_version(&pen_app), Some(1));
    assert!(source_payload_matches_canvas(&pen_app));
    let pen_events: Vec<_> = pen_app
        .workspace
        .context
        .doc
        .db
        .drain_events(pen_obs)
        .into_iter()
        .filter(|e| e.uri == SOURCE_URI)
        .collect();
    assert_eq!(pen_events.len(), 1);
}

#[test]
fn multiple_distinct_strokes_produce_one_revision_per_stroke() {
    let mut app = image_studio_app();
    let obs = app
        .workspace
        .context
        .doc
        .db
        .subscribe("multi-stroke-count", None);

    for stroke in 0..3u64 {
        let base = 0.15 + stroke as f32 * 0.25;
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: base, v: 0.3 })
            .unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag {
            u: base + 0.05,
            v: 0.4,
        })
        .unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag {
            u: base + 0.1,
            v: 0.5,
        })
        .unwrap();
        app.handle_event(HostEvent::ViewportPointerUp).unwrap();

        assert_eq!(source_version(&app), Some(stroke + 1));
        assert!(source_payload_matches_canvas(&app));
        assert_eq!(app.workspace.interactive.paint.stroke_count, stroke + 1);
        app.execute_mode_ui_action(ModeUiAction::ImageCycleColor)
            .unwrap();
    }

    let source_events: Vec<_> = app
        .workspace
        .context
        .doc
        .db
        .drain_events(obs)
        .into_iter()
        .filter(|e| e.uri == SOURCE_URI)
        .collect();
    assert_eq!(source_events.len(), 3);
}

#[test]
fn forced_flush_points_commit_pending_stroke_without_losing_paint() {
    let dir = scratch_dir("flush-points");

    // Save As + Save
    {
        let mut app = image_studio_app();
        let path = dir.join("saved.bssession");
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.25, v: 0.25 })
            .unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.35, v: 0.35 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        let after_stroke_1 = app.workspace.interactive.paint.pixels.clone();
        app.save_project_as(&path).unwrap();
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), Some(1));
        assert!(source_payload_matches_canvas(&app));

        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.65, v: 0.25 })
            .unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.75, v: 0.35 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        let after_stroke_2 = app.workspace.interactive.paint.pixels.clone();
        assert_ne!(after_stroke_2, after_stroke_1);
        app.save_project().unwrap();
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), Some(2));
        assert!(source_payload_matches_canvas(&app));

        let mut reopened = DesktopStudioApp::new_cpu_preview();
        reopened.load_session_from_path(&path).unwrap();
        assert_eq!(reopened.workspace.interactive.paint.pixels, after_stroke_2);
    }

    // Undo flushes stroke then undoes cleanly
    {
        let mut app = image_studio_app();
        let baseline = app.workspace.interactive.paint.pixels.clone();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.4, v: 0.4 })
            .unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.5, v: 0.5 })
            .unwrap();
        let painted = app.workspace.interactive.paint.pixels.clone();
        assert_ne!(painted, baseline);
        assert_eq!(source_version(&app), None);

        app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(app.workspace.interactive.paint.pixels, baseline);
        assert_eq!(source_version(&app), Some(2));
        assert!(source_payload_matches_canvas(&app));

        app.execute_mode_ui_action(ModeUiAction::ImageRedo).unwrap();
        assert_eq!(app.workspace.interactive.paint.pixels, painted);
        assert_eq!(source_version(&app), Some(3));
        assert!(source_payload_matches_canvas(&app));
    }

    // Studio switch flushes via cancel_contact()
    {
        let mut app = image_studio_app();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.3, v: 0.7 })
            .unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.4, v: 0.75 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), None);

        app.select_studio(StudioId::Cad);
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), Some(1));
        assert!(source_payload_matches_canvas(&app));
    }

    // Close event flushes via release_pointer()
    {
        let mut app = image_studio_app();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.8, v: 0.8 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), None);

        let keep_running = app.handle_event(HostEvent::Close).unwrap();
        assert!(keep_running, "dirty painted project must guard close");
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), Some(1));
        assert!(source_payload_matches_canvas(&app));
    }

    // Export PNG and GLB flush pending stroke edits
    {
        let mut app = image_studio_app();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.1, v: 0.9 })
            .unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.2, v: 0.8 })
            .unwrap();
        let expected = app.workspace.interactive.paint.pixels.clone();
        let png_path = dir.join("hero.png");
        let _ = app.export_image_png_to_path(&png_path).unwrap();
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), Some(1));
        let png_bytes = std::fs::read(&png_path).unwrap();
        let decoded =
            mediaio::png::decode_png_raw(&png_bytes, &mediaio::limits::DecodeLimits::standard_4k())
                .unwrap();
        assert_eq!(decoded.data.as_slice(), expected.as_flattened());

        app.execute_mode_ui_action(ModeUiAction::ImageCycleColor)
            .unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.9, v: 0.1 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        let glb_path = dir.join("hero.glb");
        let glb_len = app.export_dcc_hero_glb(&glb_path).unwrap();
        assert!(glb_len > 0);
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), Some(2));
        assert!(source_payload_matches_canvas(&app));
    }

    // Quick save flushes pending stroke edits
    {
        let mut app = image_studio_app();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.5, v: 0.1 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        app.handle_event(HostEvent::QuickSaveSession).unwrap();
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert_eq!(source_version(&app), Some(1));
        assert!(source_payload_matches_canvas(&app));
    }

    // open_project / new_project flush before refusing unsaved work
    {
        let mut app = image_studio_app();
        let existing = dir.join("existing.bssession");
        app.save_project_as(&existing).unwrap();
        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.5, v: 0.5 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        assert!(app.new_project().is_err());
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert!(source_payload_matches_canvas(&app));

        app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.6, v: 0.6 })
            .unwrap();
        assert!(app.workspace.interactive.paint.has_pending_commit());
        assert!(app.open_project(&existing).is_err());
        assert!(!app.workspace.interactive.paint.has_pending_commit());
        assert!(source_payload_matches_canvas(&app));
    }
}

#[test]
fn authored_graph_stroke_defers_commit_and_still_rejects_external_tamper() {
    let mut app = authored_graph_app();
    let v_before = source_version(&app).expect("authored graph commits hero source");
    let before_pixels = app.workspace.interactive.paint.pixels.clone();

    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.2, v: 0.2 })
        .unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.3, v: 0.3 })
        .unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.4, v: 0.4 })
        .unwrap();
    assert_eq!(source_version(&app), Some(v_before));
    assert!(app.workspace.interactive.paint.has_pending_commit());

    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert_eq!(source_version(&app), Some(v_before + 1));
    assert!(source_payload_matches_canvas(&app));

    // Undo / redo stay intact on authored graph.
    let painted = app.workspace.interactive.paint.pixels.clone();
    assert_ne!(painted, before_pixels);
    app.execute_mode_ui_action(ModeUiAction::ImageUndo).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels, before_pixels);
    assert_eq!(source_version(&app), Some(v_before + 2));
    app.execute_mode_ui_action(ModeUiAction::ImageRedo).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels, painted);
    assert_eq!(source_version(&app), Some(v_before + 3));

    // Tampering with AssetDb mid-stroke must fail without overwriting the external record.
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.7, v: 0.7 })
        .unwrap();
    let tampered = {
        let db = &mut app.workspace.context.doc.db;
        let rec = db.get_by_uri(SOURCE_URI).unwrap().clone();
        let mut payload = rec.payload.to_vec();
        payload[0] ^= 0x01;
        db.upsert(SOURCE_URI, rec.kind, payload, rec.metadata.clone());
        db.get_by_uri(SOURCE_URI).unwrap().clone()
    };
    let err = app
        .execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.75, v: 0.75 })
        .unwrap_err();
    assert!(err.contains("hero source changed outside the graph"));
    assert_eq!(
        app.workspace.context.doc.db.get_by_uri(SOURCE_URI),
        Some(&tampered)
    );

    // ViewportPointerUp flushes, reports the tamper error in mode_status, clears
    // pending_commit without overwriting the external record, and keeps canvas pixels.
    let pixels_before_up = app.workspace.interactive.paint.pixels.clone();
    assert_ne!(pixels_before_up, painted);
    assert!(app.handle_event(HostEvent::ViewportPointerUp).unwrap());
    assert!(
        app.mode_status
            .contains("hero source changed outside the graph")
    );
    assert!(!app.workspace.interactive.paint.has_pending_commit());
    assert_eq!(app.workspace.interactive.paint.pixels, pixels_before_up);
    assert_eq!(
        app.workspace.context.doc.db.get_by_uri(SOURCE_URI),
        Some(&tampered)
    );

    // An unrelated action is no longer permanently blocked by the failed flush.
    app.execute_mode_ui_action(ModeUiAction::CadCycleSolid)
        .unwrap();
}

#[test]
fn failed_flush_on_unrelated_action_clears_pending_commit() {
    let mut app = authored_graph_app();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.7, v: 0.7 })
        .unwrap();
    let pixels_before = app.workspace.interactive.paint.pixels.clone();
    let tampered = {
        let db = &mut app.workspace.context.doc.db;
        let rec = db.get_by_uri(SOURCE_URI).unwrap().clone();
        let mut payload = rec.payload.to_vec();
        payload[0] ^= 0x01;
        db.upsert(SOURCE_URI, rec.kind, payload, rec.metadata.clone());
        db.get_by_uri(SOURCE_URI).unwrap().clone()
    };

    let err = app
        .execute_mode_ui_action(ModeUiAction::CadCycleSolid)
        .unwrap_err();
    assert!(err.contains("hero source changed outside the graph"));
    assert!(!app.workspace.interactive.paint.has_pending_commit());
    assert_eq!(app.workspace.interactive.paint.pixels, pixels_before);
    assert_eq!(
        app.workspace.context.doc.db.get_by_uri(SOURCE_URI),
        Some(&tampered)
    );

    app.execute_mode_ui_action(ModeUiAction::CadCycleSolid)
        .unwrap();
}

#[test]
fn recovery_update_skips_while_paint_pending_and_flushes_on_fatal_path() {
    let dir = scratch_dir("recovery-pending");
    let project = dir.join("work.bssession");
    let mut app = image_studio_app();
    let mut recovery = Recovery::new(&project);
    let now = Instant::now();

    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.2, v: 0.2 })
        .unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.3, v: 0.3 })
        .unwrap();
    assert!(app.workspace.interactive.paint.has_pending_commit());

    // Mid-stroke update must skip without failing or dropping pending state.
    recovery.update(&app, now, true).unwrap();
    assert!(recovery.path().is_none());
    assert!(recovery.checkpoint(&app).is_err());

    // Once flushed, update with input=false still writes the deferred checkpoint.
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert!(!app.workspace.interactive.paint.has_pending_commit());
    let expected = app.workspace.interactive.paint.pixels.clone();
    recovery.update(&app, now, false).unwrap();
    let recovery_path = recovery.path().expect("deferred recovery copy written");
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.load_session_from_path(recovery_path).unwrap();
    assert_eq!(reopened.workspace.interactive.paint.pixels, expected);

    // Flushing before recover_before_fatal lets the fatal copy succeed.
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.6, v: 0.6 })
        .unwrap();
    assert!(app.workspace.interactive.paint.has_pending_commit());
    assert!(recovery.checkpoint(&app).is_err());
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let expected_fatal = app.workspace.interactive.paint.pixels.clone();
    let msg = app.recover_before_fatal(Some(&mut recovery), "render failed".into());
    assert!(
        msg.contains("Open the recovery copy with --session"),
        "{msg}"
    );
    let fatal_path = recovery.path().expect("fatal recovery copy written");
    let mut reopened_fatal = DesktopStudioApp::new_cpu_preview();
    reopened_fatal.load_session_from_path(fatal_path).unwrap();
    assert_eq!(
        reopened_fatal.workspace.interactive.paint.pixels,
        expected_fatal
    );
}

#[test]
fn package_export_flushes_pending_paint() {
    let dir = scratch_dir("package-export");
    let pkg_dir = dir.join("pkg");
    let mut app = image_studio_app();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.8, v: 0.8 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert_eq!(source_version(&app), Some(1));

    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.25, v: 0.25 })
        .unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.45, v: 0.45 })
        .unwrap();
    assert!(app.workspace.interactive.paint.has_pending_commit());
    let expected = app.workspace.interactive.paint.pixels.clone();

    workspace_bin::build("game-runtime", "broadsword-game");
    let summary = app.export_portable_game_package(&pkg_dir, None).unwrap();
    assert!(!summary.is_empty());
    assert!(!app.workspace.interactive.paint.has_pending_commit());
    assert_eq!(source_version(&app), Some(2));
    assert!(source_payload_matches_canvas(&app));

    let png_bytes = std::fs::read(pkg_dir.join("assets").join("hero_albedo.png")).unwrap();
    let decoded =
        mediaio::png::decode_png_raw(&png_bytes, &mediaio::limits::DecodeLimits::standard_4k())
            .unwrap();
    assert_eq!(decoded.data.as_slice(), expected.as_flattened());
}

#[test]
fn run_script_text_flushes_pending_paint_before_graph_assign() {
    let mut app = image_studio_app();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.8, v: 0.8 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    assert_eq!(source_version(&app), Some(1));

    app.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.3, v: 0.3 })
        .unwrap();
    app.execute_mode_ui_action(ModeUiAction::ImagePaintDrag { u: 0.4, v: 0.4 })
        .unwrap();
    assert!(app.workspace.interactive.paint.has_pending_commit());
    assert_eq!(source_version(&app), Some(1));

    app.run_script_text(
        "graph_new\ngraph_add image.gradient 0 0\ngraph_add image.solid 0 40 0.2\ngraph_add image.blend 80 20 0.5\ngraph_connect 0 2 a\ngraph_connect 1 2 b\ngraph_assign 2 1",
    )
    .unwrap();
    assert!(!app.workspace.interactive.paint.has_pending_commit());
    assert_eq!(app.proc_graph.node_count(), 3);
    assert!(source_version(&app).is_some());
    assert!(source_payload_matches_canvas(&app));
}
