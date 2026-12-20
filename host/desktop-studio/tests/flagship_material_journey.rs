//! Flagship end-to-end acceptance test (Roadmap 1.7 -> 4.4 -> 5.1 -> 4.3).
//!
//! Exercises the real `broadsword-studio` binary and host events across:
//! graph creation -> rewire -> paint override -> Save As -> exit -> CLI relaunch
//! (`--session` + `--script`) -> DCC & Game Preview verification -> host-event
//! undo/redo -> CLI `--export-deliverables --session` and `--package-game --session`
//! with deterministic PNG / GLB base-color pixel comparison.

use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{
        IMG_COLOR_BTN, IMG_NODE_REDO_BTN, IMG_NODE_UNDO_BTN, ModeUiAction, UiRect, hit_test_mode_ui,
    },
    studio_shell::StudioId,
    verify_portable_game_package,
    win32_host::HostEvent,
};
use mediaio::{
    limits::DecodeLimits,
    png::{PngColorType, decode_png_raw},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "material_continuity/fixture.rs"]
#[allow(dead_code)]
mod fixture;
use fixture::{canvas, compare};

const BUILD_GRAPH: &str = "graph_new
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
const ASSIGN_GRAPH: &str = "graph_assign 4 1";
const REWIRE_GRAPH: &str = "graph_rewire 2 3 a";

const INITIAL_SOLID: f32 = 0.25;
const EDITED_SOLID: f32 = 0.93;
const IN_PROCESS_SOLID: f32 = 0.55;

struct ScratchGuard(PathBuf);

impl ScratchGuard {
    fn new() -> Self {
        Self(fixture::scratch())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

struct Frames {
    source: Vec<u8>,
    game: Vec<u32>,
    dcc: Vec<u32>,
    background: Vec<u32>,
}

impl Frames {
    fn same(&self, other: &Self, context: &str) {
        compare(&self.source, &other.source)
            .unwrap_or_else(|e| panic!("{context}: source mismatch: {e}"));
        assert_eq!(diff(&self.game, &other.game), 0, "{context}: game preview");
        assert_eq!(diff(&self.dcc, &other.dcc), 0, "{context}: DCC preview");
        assert_eq!(self.background, other.background, "{context}: background");
    }

    fn changed(&self, other: &Self, context: &str) {
        let game = diff(&self.game, &other.game);
        let dcc = diff(&self.dcc, &other.dcc);
        println!("{context}: game_delta={game} dcc_delta={dcc}");
        assert!(game > 0, "{context}: game preview did not change");
        assert!(dcc > 0, "{context}: DCC preview did not change");
        assert_eq!(self.background, other.background, "{context}: background");
    }
}

fn fresh_app() -> App {
    let mut app = App::new();
    app.paused = true;
    app.hero_anim_playing = false;
    app.use_gpu_two_pass = false;
    app.camera_zoom = 0.65;
    app
}

fn run_script(app: &mut App, script: &str) {
    app.run_script_text(script).unwrap();
}

fn query_graph(app: &mut App) -> String {
    app.run_script_text("query graph").unwrap().queries[0]
        .1
        .clone()
}

fn crop(app: &App, x: usize, y: usize, w: usize, h: usize) -> Vec<u32> {
    let fb = app.framebuffer();
    (y..y + h)
        .flat_map(|row| {
            let i = row * fb.width() + x;
            fb.pixels()[i..i + w].iter().copied()
        })
        .collect()
}

fn diff<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(l, r)| l != r).count()
}

fn click_button(app: &mut App, rect: UiRect, expected: ModeUiAction) {
    let (x, y) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
    assert_eq!(
        hit_test_mode_ui(StudioId::ImageTexture, x, y, false),
        Some(expected),
        "button hit-test mismatch for {expected:?}"
    );
    app.handle_event(HostEvent::ViewportPointerDown {
        x,
        y,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
}

fn expected_rgb_for_luma(luma: f32) -> [u8; 3] {
    let s = luma.clamp(0.0, 1.0);
    [(24., 235.), (28., 140.), (36., 52.)]
        .map(|(offset, tint)| (offset + s * tint * 0.92).round().clamp(0.0, 255.0) as u8)
}

fn assert_rewired_formula(pixels: &[u8], solid: f32, skip_overrides: &[usize], label: &str) {
    assert_eq!(pixels.len(), 64 * 64 * 4);
    for i in 0..4096 {
        if skip_overrides.binary_search(&i).is_ok() {
            continue;
        }
        let x = (i % 64) as f32 / 64.0 + 1.0 / 128.0;
        let luma = 0.625 * (1.0 - x) + 0.375 * solid;
        let expected = expected_rgb_for_luma(luma);
        assert_eq!(
            &pixels[i * 4..i * 4 + 3],
            &expected,
            "{label}: pixel {i} mismatch for solid={solid}"
        );
    }
}

fn capture_views(app: &mut App, dir: &Path, label: &str) -> Frames {
    run_script(app, "switch_mode engine");
    app.step_and_render().unwrap();
    let token = app.game_preview().unwrap().material().unwrap().clone();
    let pin = token.revision();
    let source = canvas(app).to_vec();
    assert_eq!(
        *pin,
        app.workspace
            .context
            .doc
            .db
            .source_revision(pin.id)
            .unwrap()
    );
    assert_eq!(token.generation(), app.material_generation);
    assert_eq!(pin.payload_sha256, asset_db::sha256_hex(&source));
    let game = crop(app, 485, 200, 640, 360);

    app.select_studio(StudioId::Dcc);
    app.step_and_render().unwrap();
    assert!(app.hero_mesh_active);
    let dcc = crop(app, 660, 230, 290, 300);
    let background = crop(app, 394, 220, 32, 32);

    let glb_texture = fixture::export(app, &dir.join(format!("{label}.glb"))).unwrap();
    compare(&source, &glb_texture)
        .unwrap_or_else(|e| panic!("{label}: GLB base-color mismatch: {e}"));

    for uri in ["dcc://hero/albedo_preview", "dcc://hero/character_rig.glb"] {
        let derived = app.workspace.context.doc.db.get_by_uri(uri).unwrap();
        assert_eq!(derived.metadata["source_sha256"], pin.payload_sha256);
        assert_eq!(derived.metadata["source_version"], pin.version.to_string());
        assert_eq!(
            derived.metadata["source_generation"],
            token.generation().to_string()
        );
        if uri.ends_with("preview") {
            compare(&source, &derived.payload)
                .unwrap_or_else(|e| panic!("{label}: DCC preview asset mismatch: {e}"));
        }
    }

    Frames {
        source,
        game,
        dcc,
        background,
    }
}

fn decode_rgba64_png(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
    let png = decode_png_raw(&bytes, &DecodeLimits::standard_4k())
        .unwrap_or_else(|e| panic!("invalid PNG {}: {e}", path.display()));
    assert_eq!(
        (png.width, png.height, png.bit_depth, png.color_type),
        (64, 64, 8, PngColorType::Rgba),
        "unexpected PNG format in {}",
        path.display()
    );
    png.data
}

fn decode_glb_base_color_rgba64(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
    let doc = scene::gltf::import_glb(&bytes)
        .unwrap_or_else(|e| panic!("invalid GLB {}: {e:?}", path.display()));
    let primitive = doc
        .meshes
        .first()
        .and_then(|m| m.primitives.first())
        .unwrap_or_else(|| panic!("missing hero primitive in {}", path.display()));
    let texture = primitive
        .material
        .and_then(|i| doc.materials[i].base_color_texture)
        .unwrap_or_else(|| panic!("missing hero base_color_texture in {}", path.display()));
    let image_idx = doc.textures[texture.index]
        .unwrap_or_else(|| panic!("missing base color image in {}", path.display()));
    let png = decode_png_raw(&doc.images[image_idx].data, &DecodeLimits::standard_4k())
        .unwrap_or_else(|e| panic!("invalid embedded PNG in {}: {e}", path.display()));
    assert_eq!(
        (png.width, png.height, png.bit_depth, png.color_type),
        (64, 64, 8, PngColorType::Rgba),
        "unexpected embedded GLB base-color format in {}",
        path.display()
    );
    png.data
}

fn author_rewire_paint_and_save(dir: &Path, session_name: &str) -> (Frames, Vec<usize>, String) {
    let mut app = fresh_app();
    // 1. Create and assign the procedural hero material graph.
    run_script(&mut app, BUILD_GRAPH);
    run_script(&mut app, ASSIGN_GRAPH);
    let initial = capture_views(&mut app, dir, "initial");
    for i in 0..4096 {
        let x = (i % 64) as f32 / 64.0 + 1.0 / 128.0;
        let expected = expected_rgb_for_luma(0.34375 + 0.125 * x);
        assert_eq!(
            &initial.source[i * 4..i * 4 + 3],
            &expected,
            "initial pixel {i}"
        );
    }

    // 2. Rewire the graph and confirm DCC + Game Preview reflect the edit.
    run_script(&mut app, REWIRE_GRAPH);
    let wired = capture_views(&mut app, dir, "wired");
    initial.changed(&wired, "rewire");
    assert_rewired_formula(&wired.source, INITIAL_SOLID, &[], "wired");

    // 3. Paint an override using real host pointer events in Paint mode.
    run_script(&mut app, "switch_mode paint");
    click_button(&mut app, IMG_COLOR_BTN, ModeUiAction::ImageCycleColor);
    app.handle_event(HostEvent::ViewportPointerDown {
        x: 64,
        y: 176,
        right_button: false,
        shift: false,
    })
    .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let painted = capture_views(&mut app, dir, "painted");
    wired.changed(&painted, "paint_override");
    let overrides: Vec<usize> = painted
        .source
        .as_chunks::<4>()
        .0
        .iter()
        .zip(wired.source.as_chunks::<4>().0)
        .enumerate()
        .filter_map(|(i, (a, b))| (a != b).then_some(i))
        .collect();
    assert!(
        overrides.len() > 10,
        "expected paint override dab (>10 px), got {}",
        overrides.len()
    );

    // 4. Save As (`BSSESSION 3` stores authored graph, roles, and paint overrides).
    let session_path = dir.join(session_name);
    app.save_session_to_path(&session_path).unwrap();
    let raw = fs::read_to_string(&session_path).unwrap();
    assert!(
        raw.starts_with("BSSESSION 3\n"),
        "expected BSSESSION 3 header for authored graph + paint overrides"
    );
    let saved_graph = query_graph(&mut app);

    // 5. Exit process (drop all in-process state before subprocess relaunch).
    drop(app);
    (painted, overrides, saved_graph)
}

fn verify_deliverables_cli(dir: &Path, session_path: &Path, expected_rgba: &[u8]) {
    let out_dir = dir.join("deliverables");
    let output = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .args(["--session"])
        .arg(session_path)
        .args(["--export-deliverables"])
        .arg(&out_dir)
        .output()
        .expect("spawn broadsword-studio --session --export-deliverables");
    assert!(
        output.status.success(),
        "broadsword-studio --export-deliverables failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let png_pixels = decode_rgba64_png(&out_dir.join("4.4-image/hero_albedo.png"));
    compare(expected_rgba, &png_pixels).unwrap_or_else(|e| {
        panic!(
            "export-deliverables --session ignored session material in 4.4-image/hero_albedo.png: {e}"
        )
    });
    let glb_pixels = decode_glb_base_color_rgba64(&out_dir.join("4.3-dcc/hero_character.glb"));
    compare(expected_rgba, &glb_pixels).unwrap_or_else(|e| {
        panic!(
            "export-deliverables --session GLB base-color mismatch in 4.3-dcc/hero_character.glb: {e}"
        )
    });
}

fn ensure_broadsword_game_exe() {
    static BUILT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    let res = BUILT.get_or_init(|| {
        if desktop_studio::resolve_broadsword_game_exe(None).is_ok() {
            return Ok(());
        }
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| std::ffi::OsString::from("cargo"));
        let cur_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let is_release = cur_exe
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case("release"));
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                let profile_name = if is_release { "release" } else { "debug" };
                cur_exe
                    .ancestors()
                    .find(|p| {
                        p.file_name()
                            .is_some_and(|n| n.eq_ignore_ascii_case(profile_name))
                    })
                    .and_then(|p| p.parent())
                    .map(Path::to_path_buf)
            });
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or(&manifest_dir);
        let mut cmd = Command::new(cargo);
        cmd.current_dir(workspace_root).args([
            "build",
            "--locked",
            "--offline",
            "-p",
            "game-runtime",
            "--bin",
            "broadsword-game",
            "-j",
            "1",
        ]);
        if is_release {
            cmd.arg("--release");
        }
        if let Some(td) = target_dir {
            cmd.env("CARGO_TARGET_DIR", td);
        }
        let out = cmd
            .output()
            .map_err(|e| format!("failed to build broadsword-game: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "cargo build -p game-runtime --bin broadsword-game failed: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        desktop_studio::resolve_broadsword_game_exe(None).map(|_| ())
    });
    if let Err(err) = res {
        panic!("broadsword-game binary unavailable: {err}");
    }
}

fn verify_package_game_cli(dir: &Path, session_path: &Path, expected_rgba: &[u8]) {
    ensure_broadsword_game_exe();
    let out_dir = dir.join("game-package");
    let output = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .args(["--session"])
        .arg(session_path)
        .args(["--package-game"])
        .arg(&out_dir)
        .output()
        .expect("spawn broadsword-studio --session --package-game");
    assert!(
        output.status.success(),
        "broadsword-studio --package-game failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let verified_files = verify_portable_game_package(&out_dir).unwrap();
    assert!(
        verified_files >= 7,
        "expected >=7 verified package files, got {verified_files}"
    );
    let pkg_png = decode_rgba64_png(&out_dir.join("assets/hero_albedo.png"));
    compare(expected_rgba, &pkg_png)
        .unwrap_or_else(|e| panic!("package-game --session assets/hero_albedo.png mismatch: {e}"));
    let pkg_glb = decode_glb_base_color_rgba64(&out_dir.join("assets/hero_character.glb"));
    compare(expected_rgba, &pkg_glb).unwrap_or_else(|e| {
        panic!("package-game --session assets/hero_character.glb base-color mismatch: {e}")
    });
    compare(&pkg_png, &pkg_glb).expect("package-game PNG and GLB base-color must match");
}

#[test]
fn flagship_material_journey_end_to_end() {
    let scratch = ScratchGuard::new();
    let dir = scratch.path();
    let session_path = dir.join("hero.bssession");
    let edited_session_path = dir.join("hero-edited.bssession");

    let (painted, overrides, saved_graph) = author_rewire_paint_and_save(dir, "hero.bssession");

    // 6. Relaunch real binary with `--session` + `--script` to edit source node 1 and save.
    let edit_script = dir.join("edit_node1.bs");
    fs::write(
        &edit_script,
        "query graph\ngraph_set 1 value 0.93\nquery graph\nsave_session hero-edited.bssession\n",
    )
    .unwrap();
    let relaunch = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .current_dir(dir)
        .args(["--session", "hero.bssession", "--script", "edit_node1.bs"])
        .output()
        .expect("spawn broadsword-studio --session --script");
    assert!(
        relaunch.status.success(),
        "broadsword-studio --session --script failed (status={:?}): stdout={} stderr={}",
        relaunch.status.code(),
        String::from_utf8_lossy(&relaunch.stdout),
        String::from_utf8_lossy(&relaunch.stderr)
    );
    assert!(
        edited_session_path.is_file(),
        "edit script did not save hero-edited.bssession"
    );

    // 7. Reopen edited session and verify DCC + Game Preview reflect node 1 edit
    //    while paint override pixels remain preserved.
    let mut reopened = fresh_app();
    reopened
        .load_session_from_path(&edited_session_path)
        .unwrap();
    let edited_graph = query_graph(&mut reopened);
    assert_ne!(
        edited_graph, saved_graph,
        "graph did not change after CLI edit"
    );
    assert!(
        edited_graph.contains("0.93"),
        "expected edited solid node 1 value=0.93 in graph:\n{edited_graph}"
    );
    let edited = capture_views(&mut reopened, dir, "edited");
    painted.changed(&edited, "cli_node1_edit");
    for &i in &overrides {
        let p = i * 4;
        assert_eq!(
            &painted.source[p..p + 4],
            &edited.source[p..p + 4],
            "paint override lost at pixel {i} after CLI node 1 edit"
        );
    }
    assert_rewired_formula(&edited.source, EDITED_SOLID, &overrides, "edited");

    // 8. Host-event undo & redo semantics in ImageTexture studio:
    //    - `HostEvent::Undo` / `HostEvent::Redo` map to ImageUndo/ImageRedo (paint layer),
    //      persisted across reload as a single snapshot in BSSESSION 3.
    //    - Nodegraph undo/redo buttons (`IMG_NODE_UNDO_BTN` / `IMG_NODE_REDO_BTN`) undo/redo
    //      in-session parameter edits while keeping paint overrides preserved.
    run_script(&mut reopened, "switch_mode paint");
    reopened.handle_event(HostEvent::Undo).unwrap();
    assert_rewired_formula(canvas(&reopened), EDITED_SOLID, &[], "host_event_undo");
    let undone_paint = capture_views(&mut reopened, dir, "host_event_undo");
    edited.changed(&undone_paint, "host_event_undo");

    run_script(&mut reopened, "switch_mode paint");
    reopened.handle_event(HostEvent::Redo).unwrap();
    let redone_paint = capture_views(&mut reopened, dir, "host_event_redo");
    edited.same(&redone_paint, "host_event_redo");

    // In-process nodegraph edit -> host-event pointer click on nodegraph Undo/Redo buttons.
    run_script(&mut reopened, "graph_set 1 value 0.55");
    let tweaked = capture_views(&mut reopened, dir, "tweaked");
    edited.changed(&tweaked, "tweaked_node1");
    for &i in &overrides {
        let p = i * 4;
        assert_eq!(
            &painted.source[p..p + 4],
            &tweaked.source[p..p + 4],
            "paint override lost at pixel {i} after in-process node 1 edit"
        );
    }
    assert_rewired_formula(&tweaked.source, IN_PROCESS_SOLID, &overrides, "tweaked");

    run_script(&mut reopened, "switch_mode paint");
    click_button(
        &mut reopened,
        IMG_NODE_UNDO_BTN,
        ModeUiAction::ImageProcUndo,
    );
    let node_undone = capture_views(&mut reopened, dir, "node_undone");
    edited.same(&node_undone, "node_undo_restores_edited");

    run_script(&mut reopened, "switch_mode paint");
    click_button(
        &mut reopened,
        IMG_NODE_REDO_BTN,
        ModeUiAction::ImageProcRedo,
    );
    let node_redone = capture_views(&mut reopened, dir, "node_redone");
    tweaked.same(&node_redone, "node_redo_restores_tweaked");

    drop(reopened);

    // 9. Export via real CLI subprocesses and verify PNG == GLB base-color == edited session.
    assert!(session_path.is_file());
    verify_deliverables_cli(dir, &edited_session_path, &edited.source);
    verify_package_game_cli(dir, &edited_session_path, &edited.source);
}

#[test]
fn cli_export_deliverables_preserves_session_material() {
    let scratch = ScratchGuard::new();
    let dir = scratch.path();
    let (painted, _, _) = author_rewire_paint_and_save(dir, "hero.bssession");
    verify_deliverables_cli(dir, &dir.join("hero.bssession"), &painted.source);
}

#[test]
fn cli_package_game_preserves_session_material_and_overrides() {
    let scratch = ScratchGuard::new();
    let dir = scratch.path();
    let (painted, _, _) = author_rewire_paint_and_save(dir, "hero.bssession");
    verify_package_game_cli(dir, &dir.join("hero.bssession"), &painted.source);
}
