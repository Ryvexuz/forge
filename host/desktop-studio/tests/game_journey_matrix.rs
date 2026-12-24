//! Four user paths with different contracts. The editor moves relative to its
//! orbit camera and tests pickups in XZ. The runtime accelerates, grounds the
//! runner and resolves prop contacts. The image preview has its own runner.
//! A generic package opens its level for play, or runs a finite manifest smoke
//! test when asked. Only the Habit player exposes offline frame and stereo capture of a saved run.
mod scratch;
mod workspace_bin;

use asset_db::{AssetKind, AssetRevision, sha256_hex};
use desktop_studio::{
    DesktopStudioApp as App, GAME_EXE_PACKAGE_NAME, LAUNCHER_SCRIPT_NAME, StudioSessionData,
    habit_editor::{Action as Habit, Tool},
    modes_ui::ModeUiAction as Ui,
    parse_json,
    studio_shell::StudioId,
    verify_portable_game_package,
    viewport::VIEWPORT_RECT,
    win32_host::HostEvent,
};
use game_editor::HabitProject;
use game_runtime::{
    GameRuntime, InputTape,
    manifest::run_manifest_smoke_session,
    play::{FIXED_DT, GAME_HEIGHT, GAME_WIDTH, PlayableGame},
    win32_game::InputState,
};
use live_link::level::{
    LevelBiome, LevelEntity, LevelEntityKind as Kind, PlayableLevel, SculptStamp,
    TerrainHeightfield,
};
use mediaio::limits::DecodeLimits;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

/// Payload files in a package. Linux adds SDL3 and its licence.
const FILES: usize = if cfg!(target_os = "linux") { 9 } else { 7 };
const HERO: &str = "textures://hero/painted_albedo.png";
const NOTE: &str = "UNRELATED_STUDIO_DRAFT_94211";
const OUTPUTS: [(&str, &str); 3] = [
    (
        "exports://hero/painted_albedo.png",
        "assets/hero_albedo.png",
    ),
    ("dcc://hero/character_rig.glb", "assets/hero_character.glb"),
    ("audio://studio/pattern_stereo.wav", "assets/soundtrack.wav"),
];

struct Site(PathBuf);

impl Site {
    fn new() -> Self {
        let dir = scratch::create_dir(env!("CARGO_TARGET_TMPDIR"), "game-journey");
        Self(std::path::absolute(dir).unwrap())
    }

    fn sub(&self, name: &str) -> PathBuf {
        let dir = self.0.join(name);
        fs::create_dir(&dir).unwrap();
        dir
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// As in package_transaction, exercise the matching sibling on fresh targets too.

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn studio() -> App {
    let mut app = App::new_cpu_preview();
    app.paused = true;
    app.hero_anim_playing = false;
    // Generic packaging always writes a WAV. Use an empty event list.
    app.workspace.interactive.audio.steps = [[false; 16]; 4];
    app.select_studio(StudioId::ImageTexture);
    app.execute_mode_ui_action(Ui::ImageApplyProcGraph).unwrap();
    app.set_project_doc("personal_notes", NOTE.into()).unwrap();
    app.workspace.context.doc.db.upsert(
        format!("private://{NOTE}"),
        AssetKind::Script,
        NOTE.as_bytes().to_vec(),
        BTreeMap::new(),
    );
    app
}

fn runner(app: &App) -> AssetRevision {
    let db = &app.workspace.context.doc.db;
    let source = db.get_by_uri(HERO).unwrap();
    let pin = db.source_revision(source.id).unwrap();
    assert_eq!(
        pin.payload_sha256,
        sha256_hex(app.workspace.interactive.paint.pixels.as_flattened())
    );
    pin
}

fn entity(id: u64, name: &str, kind: Kind, pos: [f32; 3]) -> LevelEntity {
    LevelEntity {
        id,
        name: name.into(),
        kind,
        pos,
        yaw: 0.,
        speed: if kind == Kind::PatrolDrone { 5. } else { 0. },
    }
}

fn courtyard() -> PlayableLevel {
    let mut level = PlayableLevel::new("courtyard");
    level.biome = LevelBiome::Forest;
    level.player_spawn = [0., 4.5, 12.];
    level.heightfield = Some(TerrainHeightfield {
        ncols: 3,
        nrows: 3,
        heights: vec![1., 2., 3., 3., 4., 5., 5., 6., 7.],
    });
    level.sculpt_stamps.push(SculptStamp {
        center: [18., 0., -18.],
        radius: 6.,
        delta_y: 1.5,
    });
    level.entities = vec![
        entity(21, "start", Kind::PlayerSpawn, level.player_spawn),
        entity(37, "near", Kind::Crystal, [0., 4.25, 6.]),
        entity(48, "pillar", Kind::Prop, [0., 4., 0.]),
        entity(66, "far", Kind::Crystal, [0., 3.75, -6.]),
        entity(90, "patrol", Kind::PatrolDrone, [30., 3.375, -30.]),
    ];
    level
}

fn close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-4, "{actual} != {expected}");
}

// The measured plane has twice as much slope along Z as along X. The
// only brush stroke is clear of the route and centred on both grids.
fn height(x: f32, z: f32) -> f32 {
    let d2 = (x - 18.).powi(2) + (z + 18.).powi(2);
    4. + x / 48. + z / 24. + 1.5 * (1. - d2 / 36.).max(0.).powi(2)
}

fn tape(level: &PlayableLevel) -> InputTape {
    let mut game = PlayableGame::from_level(Some(level), false);
    let forward = InputState {
        forward: true,
        sprint: true,
        ..Default::default()
    };
    let recorded = InputTape::record(&mut game, FIXED_DT, vec![forward; 72]).unwrap();
    let decoded = InputTape::decode_text(&recorded.encode_text().unwrap()).unwrap();
    assert_eq!(decoded.frames, recorded.frames);
    assert_eq!(decoded.dt, FIXED_DT);
    decoded
}

fn check_ground(app: &App, game: &PlayableGame) {
    let mesh = &app.mutable_grid.mesh;
    assert_eq!(mesh.positions.len(), 129 * 129);
    for &[x, y, z] in &mesh.positions {
        close(y, height(x, z));
    }
    let grid = game.terrain_field();
    assert_eq!(grid.grid_n(), 64);
    assert_eq!(grid.world_size(), 96.);
    for (i, &y) in grid.heights().iter().enumerate() {
        let x = (i % 65) as f32 * 1.5 - 48.;
        let z = (i / 65) as f32 * 1.5 - 48.;
        close(y, height(x, z));
        close(y, mesh.positions[2 * (i / 65) * 129 + 2 * (i % 65)][1]);
    }
    close(game.terrain_height_at(18., -18.), 5.125);
}

fn image_preview(app: &mut App) -> Vec<u32> {
    app.step_and_render().unwrap();
    let preview = app.game_preview().unwrap();
    assert!(preview.enabled());
    assert_eq!(preview.elapsed_secs(), 0.);
    let material = preview.material().unwrap();
    assert_eq!(material.revision(), &runner(app));
    let mut expected = vec![0; 640 * 360 * 4];
    PlayableGame::new()
        .render_preview_with_document(
            &mut app.workspace.context.doc,
            app.material_generation,
            &mut expected,
            640,
            360,
        )
        .unwrap();
    let (x, y, w, h) = VIEWPORT_RECT;
    let left = (x + (w - 640) / 2) as usize;
    let top = (y + (h - 360) / 2) as usize;
    let fb = app.framebuffer();
    // Runner region used in live_material. Compare submitted Studio pixels
    // to a fresh draw of the preview's runner, independent of its cache.
    let mut visible = Vec::new();
    for y in 180..222 {
        let start = (top + y) * fb.width() + left + 288;
        let row = &fb.pixels()[start..start + 64];
        let offset = (y * 640 + 288) * 4;
        for (pixel, &bgra) in row.iter().zip(expected[offset..].as_chunks::<4>().0) {
            assert_eq!(pixel.to_le_bytes(), bgra);
        }
        visible.extend_from_slice(row);
    }
    visible
}

#[test]
fn one_tape_probes_authored_ground_pickups_and_the_solid_barrier() {
    let site = Site::new();
    let level = courtyard();
    let mut app = studio();
    app.apply_playable_level(&level).unwrap();
    let path = site.0.join("courtyard.bslevel");
    assert_eq!(app.export_level_to_path(&path).unwrap(), level);
    let before = fs::read(&path).unwrap();
    let old = runner(&app);
    app.execute_mode_ui_action(Ui::ImageToggleGamePreview)
        .unwrap();
    let original = image_preview(&mut app);
    app.execute_mode_ui_action(Ui::ImageCycleColor).unwrap();
    app.execute_mode_ui_action(Ui::ImagePaintStart { u: 0.5, v: 0.5 })
        .unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    let painted = image_preview(&mut app);
    let pin = runner(&app);
    assert_eq!(old.id, pin.id);
    assert!(pin.version > old.version);
    assert_ne!(pin.payload_sha256, old.payload_sha256);
    assert!(painted != original);
    assert!(app.playtest.is_none());
    app.execute_mode_ui_action(Ui::ImageToggleGamePreview)
        .unwrap();

    let inputs = tape(&level);
    let mut game = PlayableGame::from_level(Some(&level), false);
    check_ground(&app, &game);
    app.orbit_yaw = 0.;
    assert!(app.toggle_playtest());
    assert_eq!(
        app.playtest.as_ref().unwrap().player_pos,
        level.player_spawn
    );
    assert_eq!(game.player_pos, level.player_spawn);
    assert_eq!(
        (game.crystals.len(), game.drones.len(), game.props.len()),
        (2, 1, 1)
    );
    assert!(game.world.nav.is_blocked(16, 16));
    let contact = game.props[0].radius + 0.55;
    let mut editor_pickups = Vec::new();
    let mut runtime_pickups = Vec::new();
    let mut hit = None;
    let mut editor_min = f32::INFINITY;
    for (i, input) in inputs.frames.iter().enumerate() {
        // The general Studio playtest has two axes, no sprint or jump input.
        assert!(app.step_playtest(
            f32::from(u8::from(input.forward)),
            f32::from(u8::from(input.right)),
            inputs.dt
        ));
        game.step(input, inputs.dt);
        let pie = app.playtest.as_ref().unwrap();
        let [x, y, z] = pie.player_pos;
        close(y, height(x, z));
        editor_min = editor_min.min(x.hypot(z));
        if pie.collected_ids.len() > editor_pickups.len() {
            let id = pie.collected_ids[editor_pickups.len()];
            let obj = level.entities.iter().find(|e| e.id == id).unwrap();
            assert_eq!(obj.kind, Kind::Crystal);
            assert!((x - obj.pos[0]).hypot(z - obj.pos[2]) <= 3.);
            editor_pickups.push((i + 1, id));
        }
        let [gx, gy, gz] = game.player_pos;
        assert!(game.grounded);
        close(gy, height(gx, gz));
        if game.score() > runtime_pickups.len() {
            runtime_pickups.push(i + 1);
        }
        assert!(gx.hypot(gz) >= contact - 1e-4);
        if (gx.hypot(gz) - contact).abs() < 1e-4 {
            hit.get_or_insert(i + 1);
        }
    }
    assert_eq!(editor_pickups.first().unwrap().1, 37);
    assert_eq!(runtime_pickups.len(), 1);
    assert!(game.crystals[0].collected && !game.crystals[1].collected);
    assert!(runtime_pickups[0] < hit.unwrap());
    close(game.player_pos[2], contact);
    close(game.player_vel[2], 0.);
    assert_eq!(game.drones_moved_count(), 1);
    assert_eq!(game.world.tick, inputs.frames.len() as u64);
    let pie = app.playtest.as_ref().unwrap();
    assert_eq!(pie.total_crystals, 2);
    println!(
        "Studio pickups {editor_pickups:?}, closest approach {editor_min:.3} m, end {:?}. Runtime pickups {runtime_pickups:?}, contact {hit:?}, end {:?}",
        pie.player_pos, game.player_pos
    );
    assert!(!app.toggle_playtest());
    assert_eq!(app.export_playable_level(&level.name), level);
    assert_eq!(runner(&app), pin);
    assert_eq!(fs::read(&path).unwrap(), before);
}

fn outside(exe: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(exe);
    command
        .current_dir(cwd)
        .env("SDL_AUDIODRIVER", "dummy")
        .env_remove("LD_LIBRARY_PATH");
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("CARGO") || name.starts_with("BROADSWORD_") {
            command.env_remove(key);
        }
    }
    command
}

// Inspect every entry independently of either product manifest. The two
// executables are instead checked against the trusted sibling bytes.
fn contents(root: &Path) -> BTreeMap<String, String> {
    let mut pending = vec![root.to_owned()];
    let mut entries = BTreeMap::new();
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let key = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            assert!(!key.contains(NOTE));
            if entry.file_type().unwrap().is_dir() {
                entries.insert(key, String::new());
                pending.push(path);
                continue;
            }
            assert!(entry.file_type().unwrap().is_file(), "{key}");
            let bytes = fs::read(&path).unwrap();
            assert!(!bytes.is_empty(), "{key}");
            if key != GAME_EXE_PACKAGE_NAME && !key.starts_with("habit-player") {
                assert!(
                    !bytes.windows(NOTE.len()).any(|b| b == NOTE.as_bytes()),
                    "private document in {key}"
                );
            }
            entries.insert(key, sha256_hex(&bytes));
        }
    }
    entries
}

fn check_package_records(app: &App, dir: &Path, pin: &AssetRevision) {
    let manifest =
        parse_json(&fs::read_to_string(dir.join("export_manifest.json")).unwrap()).unwrap();
    assert_eq!(
        manifest.get("is_authored_scene").unwrap().as_bool(),
        Some(true)
    );
    assert_eq!(
        manifest.get("is_demo_fallback").unwrap().as_bool(),
        Some(false)
    );
    let records = manifest
        .get("asset_db_inventory")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(records.len(), OUTPUTS.len());
    for (uri, name) in OUTPUTS {
        let file = fs::read(dir.join(name)).unwrap();
        let row = records
            .iter()
            .find(|r| r.get("uri").unwrap().as_str() == Some(uri))
            .unwrap();
        let live = app.workspace.context.doc.db.get_by_uri(uri).unwrap();
        assert_eq!(row.get("id").unwrap().as_u64(), Some(live.id.0));
        assert_eq!(row.get("version").unwrap().as_u64(), Some(live.version));
        assert_eq!(
            row.get("sha256").unwrap().as_str().unwrap(),
            sha256_hex(&file)
        );
        assert!(live.payload.as_slice() == file, "{uri}");
        if name.ends_with(".wav") {
            assert_eq!(live.metadata["midi_events"], "0");
        } else {
            assert_eq!(live.metadata["source_uri"], HERO);
            assert_eq!(live.metadata["source_id"], pin.id.0.to_string());
            assert_eq!(live.metadata["source_version"], pin.version.to_string());
            assert_eq!(live.metadata["source_manifest_sha256"], pin.manifest_sha256);
        }
    }
}

fn inspect_game_files(dir: &Path, rgba: &[u8]) {
    let assets = dir.join("assets");
    let settings = StudioSessionData::from_text(
        &fs::read_to_string(assets.join("session.bssession")).unwrap(),
    )
    .unwrap();
    assert!(settings.is_settings_only());
    assert_eq!(settings.studio_docs().count(), 0);
    let limits = DecodeLimits::standard_4k();
    let png = fs::read(assets.join("hero_albedo.png")).unwrap();
    let raw = mediaio::png::decode_png_raw(&png, &limits).unwrap();
    assert_eq!((raw.width, raw.height, raw.bit_depth), (64, 64, 8));
    assert!(raw.data == rgba);
    let glb =
        scene::gltf::import_glb(&fs::read(assets.join("hero_character.glb")).unwrap()).unwrap();
    let hero = &glb.meshes[0].primitives[0];
    let texture = glb.materials[hero.material.unwrap()]
        .base_color_texture
        .unwrap();
    let embedded = &glb.images[glb.textures[texture.index].unwrap()];
    assert!(
        mediaio::png::decode_png_raw(&embedded.data, &limits)
            .unwrap()
            .data
            == rgba
    );
    let wav = mediaio::wav::decode_wav(&fs::read(assets.join("soundtrack.wav")).unwrap(), &limits)
        .unwrap();
    assert_eq!(
        (wav.sample_rate, wav.channels, wav.frame_count()),
        (22_050, 2, 44_100)
    );
    assert!(wav.data.iter().all(|b| *b == 0));
}

fn deferred_package(app: &mut App, dest: &Path, exe: &Path) -> PathBuf {
    let job = app
        .start_game_package_to_folder(dest, false, Some(exe))
        .unwrap();
    let start = Instant::now();
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(
            start.elapsed() < Duration::from_secs(240),
            "package job {job} stalled"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!dest.exists());
    let mut stages = fs::read_dir(dest.parent().unwrap())
        .unwrap()
        .map(Result::unwrap)
        .filter(|file| {
            file.file_name()
                .to_string_lossy()
                .starts_with(".studio-package-")
        });
    let stage = stages
        .next()
        .expect("verified package waiting for adoption")
        .path()
        .join("new");
    assert!(stages.next().is_none());
    stage
}

#[test]
fn move_the_verified_stage_then_run_its_real_launcher_from_another_folder() {
    let site = Site::new();
    let game = workspace_bin::build("game-runtime", "broadsword-game");
    let level = courtyard();
    let src = site.sub("author");
    let level_path = src.join("courtyard.bslevel");
    level.save_to_path(&level_path).unwrap();
    let mut app = studio();
    assert_eq!(app.load_level_from_path(&level_path).unwrap(), level);
    let pin = runner(&app);
    let private = app.save_project_as(&src.join("source.bssession")).unwrap();
    assert!(fs::read_to_string(private).unwrap().contains(NOTE));
    let dest = site.0.join("package");
    let stage = deferred_package(&mut app, &dest, game);
    assert_eq!(verify_portable_game_package(&stage).unwrap(), FILES);
    let files = contents(&stage);
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut names = BTreeSet::from([
        "assets",
        "assets/level.bslevel",
        "assets/hero_albedo.png",
        "assets/hero_character.glb",
        "assets/soundtrack.wav",
        "assets/session.bssession",
        "export_manifest.json",
        "PACKAGE_MANIFEST.txt",
        LAUNCHER_SCRIPT_NAME,
        GAME_EXE_PACKAGE_NAME,
    ]);
    #[cfg(target_os = "linux")]
    names.extend([
        desktop_studio::PACKAGED_SDL3,
        desktop_studio::PACKAGED_SDL3_LICENSE,
    ]);
    assert_eq!(
        files.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        names
    );
    assert_eq!(
        files[GAME_EXE_PACKAGE_NAME],
        sha256_hex(&fs::read(game).unwrap())
    );
    inspect_game_files(
        &stage,
        app.workspace.interactive.paint.pixels.as_flattened(),
    );
    assert_eq!(
        PlayableLevel::load_from_path(&stage.join("assets/level.bslevel")).unwrap(),
        level
    );
    let smoke = run_manifest_smoke_session(&stage.join("export_manifest.json"), 8).unwrap();
    assert_eq!(
        smoke.entity_names,
        level
            .entities
            .iter()
            .map(|e| e.name.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(smoke.png_sha256, files["assets/hero_albedo.png"]);
    assert_eq!(smoke.glb_sha256, files["assets/hero_character.glb"]);
    assert_eq!(smoke.wav_sha256, files["assets/soundtrack.wav"]);
    assert!(smoke.dist_moved > 0. && smoke.distinct_hashes > 1 && smoke.adaptive_tris > 0);
    app.step_and_render().unwrap();
    assert!(
        app.mode_status.starts_with("Exported game to"),
        "{}",
        app.mode_status
    );
    assert!(!stage.exists());
    check_package_records(&app, &dest, &pin);
    assert_eq!(app.project_doc("personal_notes").as_deref(), Some(NOTE));
    assert_eq!(runner(&app), pin);
    drop(app);

    let moved = site.sub("destination").join("moved game");
    fs::rename(&dest, &moved).unwrap();
    fs::remove_dir_all(&src).unwrap();
    assert_eq!(contents(&moved), files);
    let cwd = site.sub("elsewhere");
    let launch = || {
        outside(&moved.join(LAUNCHER_SCRIPT_NAME), &cwd)
            .args(["--smoke-frames", "8"])
            .output()
            .unwrap()
    };
    let audio = moved.join("assets/soundtrack.wav");
    let saved = site.0.join("held.wav");
    fs::rename(&audio, &saved).unwrap();
    assert!(verify_portable_game_package(&moved).is_err());
    let failed = launch();
    let error = String::from_utf8_lossy(&failed.stderr);
    assert!(
        !failed.status.success() && error.contains("soundtrack.wav"),
        "{error}"
    );
    fs::rename(&saved, &audio).unwrap();
    assert_eq!(verify_portable_game_package(&moved).unwrap(), FILES);
    // Invoke the launcher itself on each platform. It forwards the request
    // for eight autoplay frames instead of opening the game.
    let report = success(launch());
    for part in [
        format!(
            "manifest_verified=true level={} entities={}",
            level.name,
            level.entities.len()
        ),
        format!("entity_names=[{}]", smoke.entity_names.join(",")),
        format!("glb_sha256={}", smoke.glb_sha256),
        format!("png=64x64 png_sha256={}", smoke.png_sha256),
        format!(
            "wav=22050Hz/2ch/44100frames wav_sha256={}",
            smoke.wav_sha256
        ),
        format!(
            "frames=8 score={}/{} dist_moved={:.2}",
            smoke.score, smoke.total_crystals, smoke.dist_moved
        ),
        format!(
            "drones_moved={} distinct_hashes={} adaptive_tris={} window={}",
            smoke.drones_moved, smoke.distinct_hashes, smoke.adaptive_tris, smoke.window_backend
        ),
    ] {
        assert!(report.contains(&part), "missing {part:?} in {report}");
    }
    println!("Moved manifest smoke {report}");
    // Separately, play the same user tape from its authored seed. The launcher
    // has no tape input and does not expose the pixels or play the WAV.
    let packed = PlayableLevel::load_from_path(&moved.join("assets/level.bslevel")).unwrap();
    let input = tape(&level);
    let mut direct = PlayableGame::from_level(Some(&level), false);
    let mut relocated = PlayableGame::from_level(Some(&packed), false);
    for command in &input.frames {
        direct.step(command, input.dt);
        relocated.step(command, input.dt);
        assert_eq!(direct.player_pos, relocated.player_pos);
        assert_eq!(direct.player_vel, relocated.player_vel);
        assert_eq!(direct.score(), relocated.score());
        assert_eq!(direct.grounded, relocated.grounded);
    }
    assert_eq!(relocated.score(), 1);
    close(relocated.player_pos[2], relocated.props[0].radius + 0.55);
    let mut source_frame = vec![0; GAME_WIDTH * GAME_HEIGHT * 4];
    let mut packaged_frame = vec![0; source_frame.len()];
    direct.render_frame(&mut source_frame, GAME_WIDTH, GAME_HEIGHT);
    relocated.render_frame(&mut packaged_frame, GAME_WIDTH, GAME_HEIGHT);
    assert!(source_frame == packaged_frame);
}

// A separate, unsculpted scene with no sampled heights. The live bridge's
// flat navigation snapshot and the runner built from BSLEVEL serve different
// purposes. The latter uses procedural ground when there is no heightfield.
fn flat() -> PlayableLevel {
    let mut level = PlayableLevel::new("crossing");
    level.player_spawn = [0., 1., 12.];
    level.entities = vec![
        entity(1, "entry", Kind::PlayerSpawn, level.player_spawn),
        entity(2, "exit", Kind::Crystal, [0., 1., -12.]),
        entity(3, "post", Kind::Prop, [0., 1., 0.]),
        entity(4, "watch", Kind::PatrolDrone, [24., 1., -27.]),
    ];
    level
}

fn inspect_navigation(level: &PlayableLevel, bytes: &[u8]) {
    let mut runtime = GameRuntime::unpack_portable_bundle(bytes).unwrap();
    assert_eq!(runtime.tick, 0);
    assert_eq!(runtime.gravity_mps2, -9.81);
    assert_eq!(runtime.entities.len(), level.entities.len());
    for (original, (mass, bounce)) in
        level
            .entities
            .iter()
            .zip([(75., 0.1), (5., 0.3), (1000., 0.15), (25., 0.2)])
    {
        let actual = &runtime.entities[&original.id];
        assert_eq!(actual.id, original.id);
        assert_eq!(actual.name, original.name);
        assert_eq!(actual.pos, original.pos.map(f64::from));
        assert_eq!(actual.vel, [0.; 3]);
        assert_eq!((actual.mass_kg, actual.restitution), (mass, bounce));
        assert!(actual.asset_id.is_none());
    }
    let grid = &runtime.nav;
    assert_eq!((grid.cols, grid.rows, grid.cell_m), (32, 32, 3.));
    assert_eq!(grid.blocked.iter().filter(|v| **v).count(), 1);
    assert!(grid.is_blocked(16, 16));
    let path = grid.astar_path((16, 20), (16, 12)).unwrap();
    assert_eq!(path.len(), 11);
    assert_eq!(path[0], (16, 20));
    assert_eq!(path[10], (16, 12));
    assert!(path.iter().all(|&(c, r)| !grid.is_blocked(c, r)));
    for step in path.windows(2) {
        assert_eq!(
            step[0].0.abs_diff(step[1].0) + step[0].1.abs_diff(step[1].1),
            1
        );
    }
    // This initial snapshot has no despawns or custom allocator state. This
    // tests its actual first step, without inferring general resume support.
    runtime.step_fixed(0.01);
    assert_eq!(runtime.tick, 1);
    for actual in runtime.entities.values() {
        assert!((actual.vel[1] + 0.0981).abs() < 1e-12);
        assert!((actual.pos[1] - 0.999019).abs() < 1e-12);
    }
}

#[test]
fn live_bundle_inspects_navigation_and_the_separate_tape_then_refuses_a_heightfield() {
    let site = Site::new();
    let mut app = studio();
    let level = flat();
    app.apply_playable_level(&level).unwrap();
    let project = app
        .save_project_as(&site.0.join("matrix.bssession"))
        .unwrap();
    let command = "dcc_live_bundle crossing 24";
    app.run_script_text(command).unwrap();
    let index = app.artifact_index().unwrap();
    assert_eq!(index.len(), 5);
    let root = site.0.join("matrix_artifacts/live/game/crossing");
    let files = contents(&root);
    assert_eq!(files.len(), 5);
    let db = &app.workspace.context.doc.db;
    let mut dependencies = BTreeSet::new();
    let manifest = db
        .get_by_uri("game://bundles/crossing/bundle_manifest.json")
        .unwrap();
    for record in index.records() {
        let path = site.0.join(record.path());
        let bytes = fs::read(&path).unwrap();
        let live = db.get_by_uri(record.uri()).unwrap();
        assert_eq!(path.parent(), Some(root.as_path()));
        assert_eq!(record.bytes(), bytes.len() as u64);
        assert_eq!(record.sha256(), sha256_hex(&bytes));
        assert!(live.payload.as_slice() == bytes);
        if live.id != manifest.id {
            dependencies.insert(live.id);
        }
    }
    assert_eq!(
        db.dependencies(manifest.id)
            .into_iter()
            .collect::<BTreeSet<_>>(),
        dependencies
    );
    let bundle = PlayableLevel::load_from_path(&root.join("level.bslevel")).unwrap();
    assert_eq!(bundle, level);
    inspect_navigation(&level, &fs::read(root.join("runtime.bswgame")).unwrap());
    let replay =
        InputTape::decode_text(&fs::read_to_string(root.join("input_tape.bswtape")).unwrap())
            .unwrap();
    assert_eq!(replay.dt, FIXED_DT);
    assert_eq!(
        replay.frames,
        vec![
            InputState {
                forward: true,
                sprint: true,
                ..Default::default()
            };
            24
        ]
    );
    let mut from_level = PlayableGame::from_level(Some(&level), false);
    let mut from_bundle = PlayableGame::from_level(Some(&bundle), false);
    for input in &replay.frames {
        from_level.step(input, FIXED_DT);
    }
    replay.verify_on_game(&mut from_bundle).unwrap();
    assert_eq!(from_bundle.world.tick, 24);
    assert_eq!(from_bundle.world.entities, from_level.world.entities);
    assert_eq!(from_bundle.world.nav, from_level.world.nav);
    assert_eq!(from_bundle.player_pos, from_level.player_pos);
    assert_eq!(from_bundle.player_vel, from_level.player_vel);
    assert_eq!(from_bundle.score(), from_level.score());
    assert!(from_bundle.dist_moved > 0.);
    let report = parse_json(&fs::read_to_string(root.join("replay_report.json")).unwrap()).unwrap();
    let endpoint = report.get("player_final_pos").unwrap().as_array().unwrap();
    assert_eq!(endpoint.len(), 3);
    for (number, value) in endpoint.iter().zip(from_level.player_pos) {
        close(number.as_f64().unwrap() as f32, value);
    }
    assert_eq!(
        report.get("score").unwrap().as_usize(),
        Some(from_level.score())
    );
    close(
        report.get("player_dist_moved").unwrap().as_f64().unwrap() as f32,
        from_level.dist_moved,
    );
    println!(
        "Live export at (0,0) has Studio ground {} m and runner ground {} m. Runtime snapshot starts at y=1 m.",
        desktop_studio::sculpt::sample_terrain_height(&app.mutable_grid.mesh.positions, 0., 0.),
        from_level.terrain_height_at(0., 0.)
    );
    app.save_project().unwrap();

    let sampled = courtyard();
    app.apply_playable_level(&sampled).unwrap();
    let previous: Vec<_> = app.workspace.context.doc.db.records().cloned().collect();
    let error = app.run_script_text(command).unwrap_err();
    assert!(error.contains("heightfield"), "{error}");
    assert_eq!(app.export_playable_level(&sampled.name), sampled);
    assert_eq!(app.artifact_index().unwrap(), index);
    assert!(app.workspace.context.doc.db.records().cloned().eq(previous));
    assert_eq!(contents(&root), files);
    drop(app);
    let mut cold = App::new_cpu_preview();
    assert!(cold.open_project_checked(&project).unwrap().is_clean());
    assert_eq!(cold.artifact_index().unwrap(), index);
    cold.apply_playable_level(&level).unwrap();
    cold.run_script_text(command).unwrap();
    assert_eq!(contents(&root), files);
}

#[test]
fn authored_dimensions_reach_every_level_copy_without_changing_the_96_m_run() {
    let site = Site::new();
    let game = workspace_bin::build("game-runtime", "broadsword-game");
    let mut runs = Vec::new();
    for (name, size, scale) in [("standard", 96., 10.), ("authored", 58.25, 19.5)] {
        let dir = site.sub(name);
        let mut level = flat();
        level.terrain_world_size = size;
        level.terrain_height_scale = scale;
        let mut app = studio();
        app.apply_playable_level(&level).unwrap();
        app.save_project_as(&dir.join("matrix.bssession")).unwrap();
        app.run_script_text("dcc_live_bundle crossing 24").unwrap();
        let root = dir.join("matrix_artifacts/live/game/crossing");
        let bundled = PlayableLevel::load_from_path(&root.join("level.bslevel")).unwrap();
        assert_eq!(bundled, level, "{name} bundle");

        // Compare with the two exports that already kept the dimensions.
        let loose = dir.join("loose.bslevel");
        app.export_level_to_path(&loose).unwrap();
        assert_eq!(PlayableLevel::load_from_path(&loose).unwrap(), level);
        let package = dir.join("package");
        app.export_portable_game_package(&package, Some(game))
            .unwrap();
        assert_eq!(verify_portable_game_package(&package).unwrap(), FILES);
        assert_eq!(
            fs::read(package.join("assets/level.bslevel")).unwrap(),
            fs::read(&loose).unwrap()
        );

        // The bundle manifest reports the fixed runtime field. It identifies
        // the authored level, with its own dimensions, by hash.
        let manifest =
            parse_json(&fs::read_to_string(root.join("bundle_manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest.get("world_size_m").unwrap().as_f64(), Some(96.));
        let sealed = manifest
            .get("artifacts")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item.get("path").unwrap().as_str() == Some("level.bslevel"))
            .unwrap();
        assert_eq!(
            sealed.get("sha256").unwrap().as_str(),
            Some(sha256_hex(&fs::read(root.join("level.bslevel")).unwrap()).as_str())
        );
        let runtime = fs::read(root.join("runtime.bswgame")).unwrap();
        inspect_navigation(&level, &runtime);
        let tape = fs::read_to_string(root.join("input_tape.bswtape")).unwrap();
        InputTape::decode_text(&tape)
            .unwrap()
            .verify_on_game(&mut PlayableGame::from_level(Some(&bundled), false))
            .unwrap();
        runs.push((runtime, tape));
    }
    assert!(runs[0] == runs[1], "stored dimensions changed the run");
}

fn habit(app: &mut App, op: Habit) {
    app.execute_mode_ui_action(Ui::Habit(op)).unwrap();
}

#[test]
fn moved_habit_replays_actual_turns_and_pixels_while_a_stale_run_cannot_be_reused() {
    use Habit::*;
    // Existing unmodified stereo fixture from game-editor/tests/portable.rs.
    let pcm = [250_i16, -123, 32760, 42, -30456, 100];
    let site = Site::new();
    let player = workspace_bin::build("game-editor", "habit-player");
    let cwd = site.sub("outside");
    let project = site.sub("trails");
    let source = site.0.join("source");
    let mut app = studio();
    let pin = runner(&app);
    app.open_trail_folder(&project).unwrap();
    for action in [
        Place(0, 10),
        Select(Tool::Crystal),
        Place(0, 0),
        Place(8, 0),
        Select(Tool::Rise),
        Place(-18, 12),
        Play,
        Move(-1, 0),
    ] {
        habit(&mut app, action);
    }
    for _ in 0..6 {
        habit(&mut app, Move(1, 0));
    }
    assert_eq!(app.habit_pie_snapshot().unwrap().score, 1);
    for _ in 0..5 {
        habit(&mut app, Move(0, 1));
    }
    let end = app.habit_pie_snapshot().unwrap();
    assert_eq!((end.score, end.tick), (2, 93));
    habit(&mut app, Play);
    assert!(
        app.stage_trail_game(&source)
            .unwrap_err()
            .contains("Save Copy")
    );
    habit(&mut app, Save);
    habit(&mut app, Open);
    let saved = project.join("trail-001");
    let level = fs::read_to_string(saved.join("level.habit")).unwrap();
    let run = fs::read_to_string(saved.join("run.txt")).unwrap();
    let session =
        StudioSessionData::from_text(&fs::read_to_string(saved.join("art.bssession")).unwrap())
            .unwrap();
    assert_eq!(session.studio_docs().count(), 0);
    assert!(
        app.stage_trail_game(&source)
            .unwrap_err()
            .contains("master.wav")
    );
    assert!(!source.exists());
    fs::write(
        project.join("master.wav"),
        mediaio::encode_pcm16_stereo_wav_bytes(44_100, &pcm),
    )
    .unwrap();
    app.stage_trail_game(&source).unwrap();
    let staged = contents(&source);
    assert_eq!(
        staged.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "level.habit",
            "controls.txt",
            "music.s16le",
            "hero.rgba",
            "hero.pin",
            "geometry.mesh",
            "manifest.sha256"
        ])
    );
    let music: Vec<_> = pcm.into_iter().flat_map(i16::to_le_bytes).collect();
    assert_eq!(fs::read(source.join("music.s16le")).unwrap(), music);
    assert_eq!(
        fs::read_to_string(source.join("level.habit")).unwrap(),
        level
    );
    assert!(
        fs::read_to_string(source.join("controls.txt"))
            .unwrap()
            .ends_with(&run)
    );
    assert_eq!(staged["hero.rgba"], pin.payload_sha256);
    assert_eq!(
        fs::read_to_string(source.join("hero.pin"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
        format!("{} {} {}", pin.id.0, pin.version, pin.manifest_sha256)
    );

    let game = HabitProject::from_text(&level).unwrap();
    let doc = &mut app.workspace.context.doc;
    let mut pie = game.start_pie(doc).unwrap();
    assert_eq!(pie.game().crystals.len(), 2);
    assert!(pie.game().drones.is_empty());
    close(pie.game().terrain_height_at(-18., 12.), 0.5);
    let mut first = vec![0; GAME_WIDTH * GAME_HEIGHT * 4];
    pie.render(doc, &mut first, GAME_WIDTH, GAME_HEIGHT)
        .unwrap();
    let mut pickups = Vec::new();
    for (index, input) in HabitProject::replay_inputs(&run)
        .unwrap()
        .iter()
        .enumerate()
    {
        assert!(match index {
            0..10 => input.backward && !input.forward,
            10..70 => input.forward && !input.right,
            _ => input.right && !input.forward,
        });
        pie.step(input);
        if pie.game().score() > pickups.len() {
            pickups.push(index + 1);
        }
    }
    assert_eq!(pickups, [63, 93]);
    let mut last = vec![0; first.len()];
    pie.render(doc, &mut last, GAME_WIDTH, GAME_HEIGHT).unwrap();
    assert!(first != last);

    let game = site.0.join("verified");
    let packed = success(
        outside(player, &cwd)
            .arg("pack")
            .arg(&source)
            .arg(&game)
            .output()
            .unwrap(),
    );
    assert!(
        packed.contains("score=2/2 pickups=[63, 93] ticks=93"),
        "{packed}"
    );
    assert_eq!(
        success(
            outside(player, &cwd)
                .arg("--verify")
                .arg(&game)
                .output()
                .unwrap()
        ),
        packed
    );
    for action in [Place(18, 16), Undo, Save] {
        habit(&mut app, action);
    }
    let stale = site.0.join("stale");
    assert!(!project.join("trail-002/run.txt").exists());
    assert!(
        app.stage_trail_game(&stale)
            .unwrap_err()
            .contains("Finish the trail")
    );
    assert!(!stale.exists());
    assert_eq!(runner(&app), pin);
    assert_eq!(app.project_doc("personal_notes").as_deref(), Some(NOTE));
    drop(app);
    let moved = site.sub("destination").join("relocated trail");
    fs::rename(&game, &moved).unwrap();
    fs::remove_dir_all(&project).unwrap();
    fs::remove_dir_all(&source).unwrap();
    let files = contents(&moved);
    let name = player.file_name().unwrap().to_str().unwrap();
    assert_eq!(files.len(), staged.len() + 1);
    assert_eq!(files[name], sha256_hex(&fs::read(player).unwrap()));
    for (file, digest) in staged {
        if file != "manifest.sha256" {
            assert_eq!(files[&file], digest);
        }
    }
    let capture = site.0.join("capture");
    let replay = success(
        outside(&moved.join(name), &cwd)
            .arg("--replay")
            .arg(&capture)
            .output()
            .unwrap(),
    );
    assert_eq!(replay, packed);
    assert!(fs::read(capture.join("first.bgra")).unwrap() == first);
    assert!(fs::read(capture.join("final.bgra")).unwrap() == last);
    let mixed = fs::read(capture.join("mix.s16le")).unwrap();
    assert_eq!(mixed.len(), 93 * 735 * 4);
    // No game event has fired on the first tick. Compare the actual repeated
    // fixture there, then observe the later effects in the player's capture.
    assert!(
        mixed[..735 * 4]
            .chunks_exact(music.len())
            .all(|chunk| chunk == music)
    );
    assert!(mixed.chunks_exact(music.len()).any(|chunk| chunk != music));
    println!(
        "Moved Habit {replay}first={} last={} stereo={}",
        sha256_hex(&first),
        sha256_hex(&last),
        sha256_hex(&mixed)
    );
}

/// Open a moved package with no SDK or home folder, as on another PC. The
/// game must keep running, with its window library loaded from the package.
#[cfg(target_os = "linux")]
#[test]
fn a_moved_package_opens_for_play_with_its_own_sdl3() {
    let site = Site::new();
    let game = workspace_bin::build("game-runtime", "broadsword-game");
    let level_path = site.0.join("courtyard.bslevel");
    courtyard().save_to_path(&level_path).unwrap();
    let mut app = studio();
    app.load_level_from_path(&level_path).unwrap();
    let dest = site.0.join("package");
    app.export_portable_game_package(&dest, Some(game)).unwrap();
    drop(app);
    let moved = site.sub("other pc").join("moved game");
    fs::rename(&dest, &moved).unwrap();
    let cwd = site.sub("elsewhere");
    let start = || {
        let mut command = outside(&moved.join(LAUNCHER_SCRIPT_NAME), &cwd);
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("FORGE_") {
                command.env_remove(key);
            }
        }
        command
            .env("HOME", &cwd)
            .env_remove("XDG_DATA_HOME")
            .env("SDL_VIDEO_DRIVER", "dummy")
            .env("SDL_AUDIO_DRIVER", "dummy")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };

    let library = fs::canonicalize(moved.join(desktop_studio::PACKAGED_SDL3)).unwrap();
    // The launcher execs the game, so both have this process ID.
    let mut child = start();
    let maps = format!("/proc/{}/maps", child.id());
    let begun = Instant::now();
    let loaded = loop {
        let mapped = fs::read_to_string(&maps).unwrap_or_default();
        let sdl3: BTreeSet<_> = mapped
            .lines()
            .filter_map(|line| line.find('/').map(|at| line[at..].to_owned()))
            .filter(|path| path.contains("libSDL3"))
            .collect();
        if !sdl3.is_empty() || child.try_wait().unwrap().is_some() {
            break sdl3;
        }
        if begun.elapsed() > Duration::from_secs(60) {
            break sdl3;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Long enough to open the window and present frames.
    std::thread::sleep(Duration::from_secs(2));
    let ended = child.try_wait().unwrap();
    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        ended.is_none(),
        "the game closed by itself: {ended:?} {error}"
    );
    assert_eq!(
        loaded,
        BTreeSet::from([library.to_str().unwrap().to_owned()]),
        "{error}"
    );

    // Play is refused as well when a packaged file has changed.
    let level = moved.join("assets/level.bslevel");
    let mut bytes = fs::read(&level).unwrap();
    bytes.push(b'\n');
    fs::write(&level, bytes).unwrap();
    let output = start().wait_with_output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && error.contains("level.bslevel"),
        "{error}"
    );
}
