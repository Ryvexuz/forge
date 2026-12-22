//! H03 qualifies the actual host script and submitted materials, not a preset transcript.
use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction::*, studio_shell::StudioId,
    win32_host::HostEvent,
};
use std::{fs, path::Path};

#[path = "material_continuity/fixture.rs"]
#[allow(dead_code)]
mod fixture;
use fixture::{SOURCE, canvas, compare};

const BUILD: &str = "graph_new
graph_add image.gradient 0 0
graph_add image.solid 0 80 0.25
graph_add image.invert 150 0
graph_add image.blend 150 80 0.5
graph_add image.blend 300 40 0.75
graph_connect 0 2 a
graph_connect 0 3 a
graph_connect 1 3 b
graph_connect 2 4 a
graph_connect 3 4 b";
const ASSIGN: &str = "graph_assign 4 1";
const WIRE: &str = "graph_rewire 2 3 a";

fn run(a: &mut App, cmd: &str) {
    a.run_script_text(cmd).unwrap();
}
fn graph(a: &mut App) -> String {
    a.run_script_text("query graph").unwrap().queries[0]
        .1
        .clone()
}
fn fresh() -> App {
    let mut a = App::new();
    println!("ADAPTER={}", a.gpu_adapter_name());
    a.paused = true;
    a.hero_anim_playing = false;
    a.use_gpu_two_pass = false;
    a.camera_zoom = 0.65;
    a
}
fn material() -> App {
    let mut a = fresh();
    run(&mut a, BUILD);
    run(&mut a, ASSIGN);
    a
}
fn crop(a: &App, x: usize, y: usize, w: usize, h: usize) -> Vec<u32> {
    let fb = a.framebuffer();
    (y..y + h)
        .flat_map(|r| {
            let i = r * fb.width() + x;
            fb.pixels()[i..i + w].iter().copied()
        })
        .collect()
}
fn diff<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(a, b)| a != b).count()
}
struct Frames {
    game: Vec<u32>,
    dcc: Vec<u32>,
    source: Vec<u8>,
    background: Vec<u32>,
}
impl Frames {
    fn same(&self, b: &Frames) {
        compare(&self.source, &b.source).unwrap();
        assert_eq!(diff(&self.game, &b.game), 0);
        assert_eq!(diff(&self.dcc, &b.dcc), 0);
        assert_eq!(self.background, b.background);
    }
    fn changed(&self, b: &Frames) {
        let game = diff(&self.game, &b.game);
        let dcc = diff(&self.dcc, &b.dcc);
        println!("game_delta={game} dcc_delta={dcc}");
        assert!(game > 0 && dcc > 0);
        assert_eq!(self.background, b.background);
    }
}
fn submitted(a: &mut App, d: &Path, label: &str) -> Frames {
    run(a, "switch_mode engine");
    a.step_and_render().unwrap();
    let token = a.game_preview().unwrap().material().unwrap().clone();
    let pin = token.revision();
    let source = canvas(a).to_vec();
    assert_eq!(
        *pin,
        a.workspace.context.doc.db.source_revision(pin.id).unwrap()
    );
    assert_eq!(token.generation(), a.material_generation);
    assert_eq!(pin.payload_sha256, asset_db::sha256_hex(&source));
    let game = crop(a, 485, 200, 640, 360);
    a.select_studio(StudioId::Dcc);
    a.step_and_render().unwrap();
    assert!(a.hero_mesh_active);
    let dcc = crop(a, 660, 230, 290, 300);
    let background = crop(a, 394, 220, 32, 32);
    for (name, w, h, pixels) in [("game", 640, 360, &game), ("dcc", 290, 300, &dcc)] {
        let rgba = pixels
            .iter()
            .flat_map(|p| {
                let [b, g, r, a] = p.to_le_bytes();
                [r, g, b, a]
            })
            .collect::<Vec<_>>();
        let png = mediaio::export_rgba_png_bytes(w, h, &rgba).unwrap();
        fs::write(d.join(format!("{label}-{name}.png")), png).unwrap();
    }
    let glb = fixture::export(a, &d.join(format!("{label}.glb"))).unwrap();
    compare(&source, &glb).unwrap();
    for uri in ["dcc://hero/albedo_preview", "dcc://hero/character_rig.glb"] {
        let derived = a.workspace.context.doc.db.get_by_uri(uri).unwrap();
        assert_eq!(derived.metadata["source_sha256"], pin.payload_sha256);
        assert_eq!(derived.metadata["source_version"], pin.version.to_string());
        assert_eq!(
            derived.metadata["source_generation"],
            token.generation().to_string()
        );
        if uri.ends_with("preview") {
            compare(&source, &derived.payload).unwrap();
        }
    }
    let hash = |v: &[u32]| {
        asset_db::sha256_hex(&v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>())
    };
    println!(
        "{label} id={} v={} generation={} source={} game={} dcc={} glb={}",
        pin.id.0,
        pin.version,
        token.generation(),
        pin.payload_sha256,
        hash(&game),
        hash(&dcc),
        asset_db::sha256_hex(&glb)
    );
    Frames {
        source,
        game,
        dcc,
        background,
    }
}
#[test]
fn rewire_paint_reopen_edit_and_undo_reach_both_views_and_glb() {
    let d = fixture::scratch();
    let mut a = material();
    let first = submitted(&mut a, &d, "first");
    run(&mut a, WIRE);
    let wired = submitted(&mut a, &d, "wired");
    first.changed(&wired);
    // Closed forms for the two weighted paths from the gradient and solid.
    for i in 0..4096 {
        let x = (i % 64) as f32 / 64.0 + 1.0 / 128.0;
        for (texture, luma) in [(&first, 0.34375 + 0.125 * x), (&wired, 0.71875 - 0.625 * x)] {
            let rgb = [(24., 235.), (28., 140.), (36., 52.)]
                .map(|(offset, tint)| (offset + luma * tint * 0.92).round() as u8);
            assert_eq!(&texture.source[i * 4..i * 4 + 3], &rgb);
        }
    }
    run(&mut a, "graph_undo");
    first.same(&submitted(&mut a, &d, "undo_wire"));
    run(&mut a, "graph_redo");
    wired.same(&submitted(&mut a, &d, "redo_wire"));
    run(&mut a, "switch_mode paint");
    a.execute_mode_ui_action(ImageCycleColor).unwrap();
    a.handle_event(HostEvent::ViewportPointerDown {
        x: 64,
        y: 176,
        right_button: false,
        shift: false,
    })
    .unwrap();
    a.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let painted = submitted(&mut a, &d, "painted");
    let covered: Vec<_> = painted
        .source
        .as_chunks::<4>()
        .0
        .iter()
        .zip(wired.source.as_chunks::<4>().0)
        .enumerate()
        .filter_map(|(i, (a, b))| (a != b).then_some(i))
        .collect();
    assert!(covered.len() > 10);
    let path = d.join("hero.bssession");
    a.save_session_to_path(&path).unwrap();
    let saved_graph = graph(&mut a);
    let mut b = fresh();
    b.load_session_from_path(&path).unwrap();
    assert_eq!(graph(&mut b), saved_graph);
    painted.same(&submitted(&mut b, &d, "restored"));
    run(&mut b, "graph_set 1 value 0.93");
    let edited = submitted(&mut b, &d, "edited");
    painted.changed(&edited);
    for i in &covered {
        let p = i * 4;
        assert_eq!(
            &painted.source[p..p + 4],
            &edited.source[p..p + 4],
            "lost paint at {i}"
        );
    }
    println!("overrides={}", covered.len());
    run(&mut b, "graph_undo");
    painted.same(&submitted(&mut b, &d, "undone"));
    run(&mut b, "graph_redo");
    edited.same(&submitted(&mut b, &d, "redone"));
    b.execute_mode_ui_action(ImageUndo).unwrap();
    let base = canvas(&b).to_vec();
    assert_ne!(base, edited.source);
    run(&mut b, "graph_undo");
    compare(&wired.source, canvas(&b)).unwrap();
    b.execute_mode_ui_action(ImageRedo).unwrap();
    compare(&painted.source, canvas(&b)).unwrap();
}
#[test]
fn invalid_drafts_and_stale_sources_do_not_change_the_live_material() {
    let mut a = material();
    let old = a.capture_project().unwrap();
    let text = graph(&mut a);
    for bad in [
        "graph_set 1 value NaN",
        "graph_set 1 value 1.1",
        "graph_set 1 width 128",
        "graph_set 0 factor 0.3",
        "graph_rewire 4 3 a",
        "graph_rewire 2 3 b",
        "graph_rewire 1 3 unknown",
    ] {
        assert!(a.run_script_text(bad).is_err(), "accepted {bad}");
        assert_eq!(a.capture_project().unwrap(), old);
        assert_eq!(graph(&mut a), text);
    }
    run(&mut a, "graph_new");
    for bad in [
        "graph_add asset/foo.bsg 1 2",
        "graph_add image.gradient 1 2 4096",
        "graph_add math.constant 0 0 7",
        "graph_add image.gradient NaN 0",
        "graph_assign 4 1",
    ] {
        assert!(a.run_script_text(bad).is_err(), "{bad}");
    }
    run(
        &mut a,
        "graph_add image.solid 0 0 0.4\ngraph_add image.blend 20 0 0.75\ngraph_connect 0 1 a",
    );
    assert!(a.run_script_text("graph_assign 1 0").is_err());
    assert!(a.capture_project().is_err());
    run(&mut a, "graph_abort");
    assert_eq!(a.capture_project().unwrap(), old);
    let db = &mut a.workspace.context.doc.db;
    let source = db.get_by_uri(SOURCE).unwrap().clone();
    let mut pixels = source.payload.to_vec();
    pixels[0] ^= 1;
    db.upsert(SOURCE, source.kind, pixels, source.metadata.clone());
    let changed = db.get_by_uri(SOURCE).unwrap().clone();
    assert!(a.run_script_text("graph_set 1 value 0.92").is_err());
    assert_eq!(
        a.workspace.context.doc.db.get_by_uri(SOURCE),
        Some(&changed)
    );
    assert_eq!(graph(&mut a), text);
}

#[test]
fn saved_roles_and_shape_are_validated_before_loading() {
    let mut a = material();
    let d = fixture::scratch();
    let path = d.join("invalid.bssession");
    let prior = a.capture_project().unwrap();
    let saved = prior.to_text();
    assert!(saved.starts_with("BSSESSION 3\n"));
    let (body, _) = saved.rsplit_once("session_sha256=").unwrap();
    for (from, to) in [
        ("image.gradient", "asset/secret.bsg"),
        ("width=64", "width=4096"),
        ("height=64", "height=0"),
        ("roles=4,1", "roles=3,1"),
        ("factor=0.75", "factor=0.1"),
        ("value=0.25", "value=NaN"),
        ("payload=", "payload=f"),
    ] {
        let corrupt = body.replacen(from, to, 1);
        assert_ne!(corrupt, body, "missing {from}");
        fs::write(
            &path,
            format!(
                "{corrupt}session_sha256={}\n",
                asset_db::sha256_hex(corrupt.as_bytes())
            ),
        )
        .unwrap();
        assert!(a.load_session_from_path(&path).is_err(), "accepted {to}");
        assert_eq!(a.capture_project().unwrap(), prior);
        assert_eq!(a.material_generation, 0);
    }
}

#[test]
fn equal_color_paint_is_an_override_after_reload_and_parameter_edits() {
    let mut a = fresh();
    let script = "graph_new
graph_add image.blend 20 10 0.5
graph_add image.solid 0 0 0.42
graph_add image.solid 0 30 0.2
graph_add image.blur 10 30
graph_connect 1 0 a
graph_connect 2 3 a
graph_connect 3 0 b";
    let response = a.run_script_text(script).unwrap();
    assert_eq!(
        response
            .queries
            .iter()
            .map(|p| p.1.as_str())
            .collect::<Vec<_>>(),
        ["0", "1", "2", "3"]
    );
    let wired = graph(&mut a);
    run(&mut a, "graph_disconnect 0 a");
    assert!(a.run_script_text("graph_assign 0 1").is_err());
    run(&mut a, "graph_undo");
    assert_eq!(graph(&mut a), wired);
    let rejected = a.run_script_text("graph_rewire 0 3 a").unwrap_err();
    assert!(rejected.contains("Cycle"));
    assert_eq!(graph(&mut a), wired);
    run(&mut a, "graph_assign 0 1");
    let original = canvas(&a).to_vec();
    let color = a.workspace.interactive.paint.pixels[0];
    a.workspace.interactive.paint.brush_color = color;
    a.execute_mode_ui_action(ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    a.handle_event(HostEvent::ViewportPointerUp).unwrap();
    compare(&original, canvas(&a)).unwrap();
    let dir = fixture::scratch();
    let saved = dir.join("same.bssession");
    a.save_session_to_path(&saved).unwrap();
    a.load_session_from_path(&saved).unwrap();
    run(&mut a, "graph_set 2 value 0.94");
    let paint = &a.workspace.interactive.paint;
    assert_eq!(
        paint.pixels[32 * 64 + 32],
        color,
        "a same-color dab became transparent"
    );
    let base = paint.pixels[0];
    assert_ne!(base, color);
    a.execute_mode_ui_action(ImageUndo).unwrap();
    assert!(
        a.workspace
            .interactive
            .paint
            .pixels
            .iter()
            .all(|p| *p == base)
    );
    a.execute_mode_ui_action(ImageRedo).unwrap();
    let painted = canvas(&a).to_vec();
    a.execute_mode_ui_action(ImageCycleProcSolid).unwrap();
    assert_eq!(a.workspace.interactive.paint.pixels[32 * 64 + 32], color);
    a.execute_mode_ui_action(ImageProcUndo).unwrap();
    compare(&painted, canvas(&a)).unwrap();
    let (_, edits) = a.export_image_png_to_scratch().unwrap();
    let png = a
        .workspace
        .context
        .doc
        .db
        .get_by_uri("exports://hero/painted_albedo.png")
        .unwrap();
    assert_eq!(edits, png.payload.len());
    let decoded =
        mediaio::png::decode_png_raw(&png.payload, &mediaio::limits::DecodeLimits::standard_4k())
            .unwrap();
    compare(&painted, &decoded.data).unwrap();
}

#[cfg(windows)]
#[test]
fn failed_promotion_does_not_discard_authored_state_or_replace_the_file() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = fixture::scratch();
    let path = dir.join("last-good.bssession");
    let mut a = material();
    a.save_session_to_path(&path).unwrap();
    let good = fs::read(&path).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    run(&mut a, WIRE);
    a.execute_mode_ui_action(ImagePaintStart { u: 0.9, v: 0.1 })
        .unwrap();
    a.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let active = a.capture_project().unwrap();
    assert!(a.save_session_to_path(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), good);
    assert_eq!(a.capture_project().unwrap(), active);
    drop(held);
    a.save_session_to_path(&path).unwrap();
    assert_ne!(fs::read(&path).unwrap(), good);
    assert_eq!(
        desktop_studio::StudioSessionData::load_from_path(&path)
            .unwrap()
            .to_text(),
        active.to_text()
    );
}

#[test]
fn node_budget_and_recreated_asset_are_enforced_before_an_edit() {
    let mut a = material();
    let original = graph(&mut a);
    run(&mut a, "graph_new");
    for i in 0..64 {
        run(&mut a, &format!("graph_add image.gradient {i} 0"));
    }
    let full = graph(&mut a);
    assert!(a.run_script_text("graph_add image.gradient 0 0").is_err());
    assert_eq!(graph(&mut a), full);
    run(&mut a, "graph_abort");
    let source = a.workspace.context.doc.db.remove_by_uri(SOURCE).unwrap();
    assert!(a.run_script_text("graph_set 1 value 0.45").is_err());
    assert!(a.workspace.context.doc.db.get_by_uri(SOURCE).is_none());
    let replacement = a.workspace.context.doc.db.upsert(
        SOURCE,
        source.kind,
        source.payload.to_vec(),
        source.metadata,
    );
    assert_ne!(replacement, source.id);
    let unchanged = a
        .workspace
        .context
        .doc
        .db
        .source_revision(replacement)
        .unwrap();
    assert!(a.run_script_text("graph_set 1 value 0.45").is_err());
    assert!(a.execute_mode_ui_action(ImageCycleProcSolid).is_err());
    assert_eq!(graph(&mut a), original);
    assert_eq!(
        a.workspace
            .context
            .doc
            .db
            .source_revision(replacement)
            .unwrap(),
        unchanged
    );
}
