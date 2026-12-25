//! The live DCC preset consumes one verified image for asset publication and rendering.
use asset_db::{AssetKind, AssetRecord, sha256_hex};
use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::ModeUiAction::*,
    studio_shell::{StudioId, StudioWorkspace, execute_studio_preset},
};

const SOURCE: &str = "textures://hero/painted_albedo.png";
const PREVIEW: &str = "dcc://hero/albedo_preview";
const MESH: &str = "dcc://hero/character_mesh";
const PNG: &str = "exports://hero/painted_albedo.png";
const GLB: &str = "dcc://hero/character_rig.glb";

fn asset<'a>(ws: &'a StudioWorkspace, uri: &str) -> &'a AssetRecord {
    ws.context.doc.db.get_by_uri(uri).unwrap()
}

fn verify_binding(ws: &StudioWorkspace, generation: u64, uri: &str) {
    let output = asset(ws, uri);
    let source = asset(ws, SOURCE);
    assert_ne!(source.id, output.id);
    assert_eq!(output.metadata["material"], "hero/base_color");
    assert_eq!(output.metadata["source_uri"], SOURCE);
    assert_eq!(
        output.metadata["source_version"],
        source.version.to_string()
    );
    assert_eq!(output.metadata["source_generation"], generation.to_string());
    assert_eq!(output.metadata["source_id"], source.id.0.to_string());
    assert_eq!(
        output.metadata["source_sha256"],
        sha256_hex(&source.payload)
    );
    assert_eq!(
        output.metadata["source_manifest_sha256"],
        ws.context
            .doc
            .db
            .source_revision(source.id)
            .unwrap()
            .manifest_sha256
    );
    assert_eq!(
        output.metadata["source_layout"],
        "64x64/rgba8/srgb/straight/top-left"
    );
    if uri == PREVIEW {
        assert_eq!(output.payload, source.payload);
        let edges = ws.context.doc.db.dependencies(output.id);
        assert!(edges.contains(&source.id));
        assert!(edges.contains(&asset(ws, MESH).id));
        assert_eq!(edges.len(), 2);
        assert_eq!(ws.interactive.paint.dcc_preview_error(), None);
    }
}

#[test]
fn preset_tracks_the_committed_asset_and_requires_explicit_rebinding() {
    let mut ws = StudioWorkspace::default();
    execute_studio_preset(&mut ws, StudioId::ImageTexture).unwrap();
    let first = asset(&ws, SOURCE).clone();
    // The draft is intentionally different. Binding must fetch the database bytes.
    ws.interactive.paint.pixels[51][0] ^= 1;
    execute_studio_preset(&mut ws, StudioId::Dcc).unwrap();
    verify_binding(&ws, 0, PREVIEW);
    let valid = asset(&ws, PREVIEW).clone();
    let db = &mut ws.context.doc.db;
    let paint = &mut ws.interactive.paint;
    assert!(paint.export_png_and_publish(db).is_err());
    assert_eq!(db.get(first.id), Some(&first));
    assert!(db.get_by_uri(PNG).is_none());

    let mut wrong = first.metadata.clone();
    wrong.insert("format".into(), "png".into());
    let mut huge = first.metadata.clone();
    huge.insert("width".into(), usize::MAX.to_string());
    for (kind, bytes, meta) in [
        (AssetKind::Texture, first.payload.to_vec(), wrong),
        (AssetKind::Texture, first.payload.to_vec(), huge),
        (
            AssetKind::Texture,
            first.payload[4..].to_vec(),
            first.metadata.clone(),
        ),
        (
            AssetKind::Mesh,
            first.payload.to_vec(),
            first.metadata.clone(),
        ),
    ] {
        db.upsert(SOURCE, kind, bytes, meta);
        assert!(paint.sync_dcc_preview(db).is_err());
        assert!(paint.dcc_preview_error().is_some());
        assert_eq!(db.get(valid.id), Some(&valid));
    }
    db.remove_by_uri(SOURCE).unwrap();
    assert!(paint.sync_dcc_preview(db).is_err());
    assert!(paint.dcc_preview_error().unwrap().contains("missing"));
    paint.commit_to_asset_db(db).unwrap();
    assert_ne!(db.get_by_uri(SOURCE).unwrap().id, first.id);
    assert!(paint.dcc_preview_error().unwrap().contains("rebind"));
    assert_eq!(db.get(valid.id), Some(&valid));
    execute_studio_preset(&mut ws, StudioId::Dcc).unwrap();
    verify_binding(&ws, 0, PREVIEW);
    assert_ne!(asset(&ws, PREVIEW).payload, valid.payload);
}

fn crop(app: &App, x: usize, y: usize, w: usize, h: usize) -> Vec<u32> {
    let fb = app.framebuffer();
    let mut pixels = Vec::new();
    for row in y..y + h {
        let offset = row * fb.width() + x;
        pixels.extend_from_slice(&fb.pixels()[offset..offset + w]);
    }
    pixels
}

fn draw(app: &mut App) -> (Vec<u32>, Vec<u32>) {
    app.select_studio(StudioId::Dcc);
    app.step_and_render().unwrap();
    verify_binding(&app.workspace, app.material_generation, PREVIEW);
    let torso = crop(app, 660, 230, 290, 300);
    let corner = crop(app, 394, 220, 32, 32);
    let source = asset(&app.workspace, SOURCE);
    let hash = sha256_hex(
        &torso
            .iter()
            .flat_map(|pixel| pixel.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    println!(
        "frame={} generation={} source={} version={} texture={} crop={hash}",
        app.frame_index,
        app.material_generation,
        source.id.0,
        source.version,
        sha256_hex(&source.payload)
    );
    app.select_studio(StudioId::ImageTexture);
    (torso, corner)
}

#[test]
fn bound_preview_and_frame_follow_paint_undo_redo_graph_and_reload() {
    let mut app = App::new();
    println!("ADAPTER={}", app.gpu_adapter_name());
    app.paused = true;
    app.hero_anim_playing = false;
    app.use_gpu_two_pass = false;
    app.camera_zoom = 0.65;
    app.execute_mode_ui_action(ImageApplyProcGraph).unwrap();
    app.select_studio(StudioId::Dcc);
    app.run_active_preset().unwrap();
    assert!(app.hero_mesh_active);
    let a = draw(&mut app);
    let source_a = asset(&app.workspace, SOURCE).clone();
    let mesh = asset(&app.workspace, MESH).clone();
    let other = app.workspace.context.doc.db.upsert(
        "textures://other",
        AssetKind::Texture,
        vec![7; 16],
        Default::default(),
    );
    let unrelated = app.workspace.context.doc.db.get(other).unwrap().clone();
    app.execute_mode_ui_action(ImageCycleColor).unwrap();
    app.execute_mode_ui_action(ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    app.handle_event(desktop_studio::win32_host::HostEvent::ViewportPointerUp)
        .unwrap();
    let saved = app.capture_project().unwrap();
    let b = draw(&mut app);
    let source_b = asset(&app.workspace, SOURCE).clone();
    assert_ne!(source_b.payload, source_a.payload);
    assert_eq!(source_b.version, source_a.version + 1);
    assert_eq!(source_a.id, source_b.id);
    let changes = a.0.iter().zip(&b.0).filter(|(a, b)| a != b).count();
    println!("changed_crop_pixels={changes}");
    assert!(changes > 0);
    assert_eq!(a.1, b.1);

    let observer = app.workspace.context.doc.db.subscribe("no churn", None);
    app.execute_mode_ui_action(ImageCommitAssetDb).unwrap();
    assert!(draw(&mut app) == b, "same commit changed the frame");
    assert!(
        app.workspace
            .context
            .doc
            .db
            .drain_events(observer)
            .is_empty()
    );
    app.execute_mode_ui_action(ImageUndo).unwrap();
    assert_eq!(asset(&app.workspace, SOURCE).payload, source_a.payload);
    assert_eq!(asset(&app.workspace, SOURCE).version, source_b.version + 1);
    assert!(draw(&mut app) == a, "undo did not restore the original frame");
    app.execute_mode_ui_action(ImageRedo).unwrap();
    assert_eq!(asset(&app.workspace, SOURCE).version, source_b.version + 2);
    assert!(draw(&mut app) == b, "redo did not restore the painted frame");
    // Simulate another producer committing A while the editor canvas still holds B.
    // An implementation that merely redraws the canvas would show the wrong image.
    app.workspace.context.doc.db.upsert(
        SOURCE,
        AssetKind::Texture,
        source_a.payload.to_vec(),
        source_a.metadata.clone(),
    );
    assert!(draw(&mut app) == a, "draw ignored a document edit");
    assert_eq!(
        app.workspace.interactive.paint.pixels.as_flattened(),
        source_b.payload.as_slice()
    );
    app.execute_mode_ui_action(ImageCycleProcSolid).unwrap();
    verify_binding(&app.workspace, 0, PREVIEW);
    assert_ne!(asset(&app.workspace, SOURCE).payload, source_b.payload);
    app.apply_session(&saved).unwrap();
    assert_eq!(asset(&app.workspace, SOURCE), &source_b);
    verify_binding(&app.workspace, 1, PREVIEW);
    let preview = asset(&app.workspace, PREVIEW).clone();
    app.apply_session(&saved).unwrap();
    assert_eq!(asset(&app.workspace, PREVIEW).version, preview.version + 1);
    assert_eq!(asset(&app.workspace, PREVIEW).payload, preview.payload);
    verify_binding(&app.workspace, 2, PREVIEW);
    let (path, _) = app.export_image_png_to_scratch().unwrap();
    assert!(app.mode_status.contains(PNG));
    assert_eq!(app.workspace.context.selected_uri.as_deref(), Some(SOURCE));
    app.export_dcc_hero_glb(&path.with_extension("glb"))
        .unwrap();
    assert_eq!(asset(&app.workspace, SOURCE), &source_b);
    verify_binding(&app.workspace, 2, PNG);
    verify_binding(&app.workspace, 2, GLB);
    assert_eq!(asset(&app.workspace, MESH), &mesh);
    assert_eq!(app.workspace.context.doc.db.get(other), Some(&unrelated));
}
