use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::ModeUiAction::*,
    studio_shell::{
        StudioAction, StudioId, StudioMode, StudioWorkspace, apply_studio_action,
        execute_studio_preset,
    },
};
use mediaio::{
    limits::DecodeLimits,
    png::{PngColorType, decode_png_raw},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub const SOURCE: &str = "textures://hero/painted_albedo.png";

pub fn scratch() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = foundation::native::resolve_scratch_dir(None);
    fs::create_dir_all(&root).unwrap();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let pid = std::process::id();
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = root.join(format!("studio-material-{pid}-{nonce}-{seq}"));
    fs::create_dir(&dir).unwrap();
    dir
}

pub fn canvas(app: &App) -> &[u8] {
    app.workspace.interactive.paint.pixels.as_flattened()
}

pub fn compare(expected: &[u8], actual: &[u8]) -> Result<(), String> {
    assert_eq!(expected.len(), 64 * 64 * 4);
    if expected.len() != actual.len() {
        return Err(format!(
            "expected {} RGBA bytes, got {}",
            expected.len(),
            actual.len()
        ));
    }
    let changed = expected
        .as_chunks::<4>()
        .0
        .iter()
        .zip(actual.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    if changed != 0 {
        return Err(format!("{changed} of 4096 pixels differ"));
    }
    Ok(())
}

// Follow the exported hero primitive's material, never the first PNG in the file.
pub fn export(app: &mut App, path: &Path) -> Result<Vec<u8>, String> {
    app.select_studio(StudioId::Dcc);
    app.export_dcc_hero_glb(path)?;
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let doc = scene::gltf::import_glb(&bytes).map_err(|e| format!("invalid GLB: {e:?}"))?;
    let primitive = doc
        .meshes
        .first()
        .and_then(|m| m.primitives.first())
        .ok_or("missing hero primitive")?;
    let texture = primitive
        .material
        .and_then(|i| doc.materials[i].base_color_texture)
        .ok_or("missing hero base color")?;
    let image = &doc.images[doc.textures[texture.index].ok_or("missing base color image")?];
    let png = decode_png_raw(
        &image.data.read().map_err(|e| e.to_string())?,
        &DecodeLimits::standard_4k(),
    )
    .map_err(|e| e.to_string())?;
    if (png.width, png.height, png.bit_depth, png.color_type) != (64, 64, 8, PngColorType::Rgba) {
        return Err("expected a 64 × 64 RGBA8 base color".into());
    }
    Ok(png.data)
}

pub fn author(app: &mut App, dir: &Path) -> (Vec<u8>, Vec<u8>) {
    app.paused = true;
    println!("ADAPTER={}", app.gpu_adapter_name());
    app.select_studio(StudioId::ImageTexture);
    let initial = canvas(app).to_vec();
    app.execute_mode_ui_action(ImageApplyProcGraph).unwrap();
    let graph = canvas(app).to_vec();
    assert_ne!(initial, graph);
    app.save_session_to_path(&dir.join("graph.bssession"))
        .unwrap();
    app.execute_mode_ui_action(ImageCycleColor).unwrap();
    app.execute_mode_ui_action(ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    app.handle_event(desktop_studio::win32_host::HostEvent::ViewportPointerUp)
        .unwrap();
    let painted = canvas(app).to_vec();
    assert_ne!(graph, painted);
    app.save_session_to_path(&dir.join("painted.bssession"))
        .unwrap();
    let source = app.workspace.context.doc.db.get_by_uri(SOURCE).unwrap();
    compare(&painted, &source.payload).unwrap();
    compare(&painted, &export(app, &dir.join("original.glb")).unwrap()).unwrap();
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(ImageUndo).unwrap();
    compare(&graph, canvas(app)).unwrap();
    app.execute_mode_ui_action(ImageRedo).unwrap();
    compare(&painted, canvas(app)).unwrap();
    (graph, painted)
}

// Keep a snapshot of the automatic result before a manual refresh can repair it.
pub fn preview() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut ws = StudioWorkspace::default();
    apply_studio_action(&mut ws, StudioAction::PaintDabAndCommit { u: 0.5, v: 0.5 }).unwrap();
    let uri = execute_studio_preset(&mut ws, StudioId::Dcc)
        .unwrap()
        .artifact_uri;
    let source = ws.context.doc.db.get_by_uri(SOURCE).unwrap().clone();
    let first = ws.context.doc.db.get_by_uri(&uri).unwrap().clone();
    compare(&source.payload, &first.payload).unwrap();
    let observer = ws.context.doc.db.subscribe("material check", None);
    ws.interactive.paint.cycle_color();
    apply_studio_action(
        &mut ws,
        StudioAction::PaintDabAndCommit { u: 0.25, v: 0.25 },
    )
    .unwrap();
    ws.switch_mode(StudioMode::Engine);
    ws.switch_mode(StudioMode::Model);
    let events = ws.context.doc.db.drain_events(observer);
    let edited = ws.context.doc.db.get_by_uri(SOURCE).unwrap().clone();
    assert_eq!(source.id, edited.id);
    assert!(edited.version > source.version);
    assert!(
        events
            .iter()
            .any(|e| e.id == edited.id && e.version == edited.version)
    );
    assert_ne!(source.payload, edited.payload);
    let automatic = ws.context.doc.db.get_by_uri(&uri).unwrap().payload.to_vec();
    execute_studio_preset(&mut ws, StudioId::Dcc).unwrap();
    let manual = ws.context.doc.db.get_by_uri(&uri).unwrap().payload.to_vec();
    (edited.payload.to_vec(), automatic, manual)
}
