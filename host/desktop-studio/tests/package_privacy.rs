//! W22: reopening private work must not make it part of a published game.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use asset_db::{AssetKind, sha256_hex};
use desktop_studio::asset_gen::profiles::AssetGenProfileStore;
use desktop_studio::studio_shell::StudioId;
use desktop_studio::{
    DesktopStudioApp, GAME_EXE_PACKAGE_NAME, JsonValue, LAUNCHER_SCRIPT_NAME, StudioCliInputs,
    StudioSessionData, parse_json, verify_portable_game_package,
};
use live_link::level::{LevelEntity, LevelEntityKind};
use live_link::{PlayableLevel, export_glb_bytes, import_glb_mesh_bytes};
use timeline::time::Time;

mod scratch;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "private_parent",
        ))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Like the cross-studio suite, use the real workspace player even on a fresh target.
fn player() -> &'static Path {
    static GAME: OnceLock<PathBuf> = OnceLock::new();
    GAME.get_or_init(|| {
        let path = Path::new(env!("CARGO_BIN_EXE_broadsword-studio"))
            .with_file_name(GAME_EXE_PACKAGE_NAME);
        if !path.is_file() {
            let profile = path.parent().unwrap();
            let mut build = Command::new(env!("CARGO"));
            build
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .args([
                    "build",
                    "--locked",
                    "--offline",
                    "-p",
                    "game-runtime",
                    "--bin",
                    "broadsword-game",
                ])
                .env("CARGO_TARGET_DIR", profile.parent().unwrap());
            if profile.ends_with("release") {
                build.arg("--release");
            }
            assert!(build.status().unwrap().success() && path.is_file());
        }
        path
    })
}

// A real glTF extras object is part of the selected GLB, including its padding.
fn glb_with_extras() -> Vec<u8> {
    let mut bytes = export_glb_bytes(
        "selected_triangle",
        &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
        &[[0., 0., 1.]; 3],
        &[[0.5, 0.4, 0.3]; 3],
        &[[0, 1, 2]],
    )
    .unwrap();
    let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    assert_eq!(bytes[20], b'{');
    let mut extras = br#""extras":{"note":"embedded_by_author"},"#.to_vec();
    extras.resize(extras.len().next_multiple_of(4), b' ');
    let new_len = json_len + extras.len() as u32;
    bytes.splice(21..21, extras);
    let total = bytes.len() as u32;
    bytes[8..12].copy_from_slice(&total.to_le_bytes());
    bytes[12..16].copy_from_slice(&new_len.to_le_bytes());
    bytes
}

const PRIVATE_PROJECT: &[&str] = &[
    "private_parent",
    "private_source",
    "private_edit",
    "private_take",
    "private_profile",
    "private_sum",
    "private_unknown",
    "private_folder",
    "schema=model_scene_v1",
    "image.gradient",
];

const MATERIAL: &str = "graph_new
graph_add image.gradient 0 0
graph_add image.solid 0 40 0.2
graph_add image.blend 80 20 0.5
graph_connect 0 2 a
graph_connect 1 2 b
graph_assign 2 1";

fn save_private_project(root: &Path, path: &Path) {
    let mut app = DesktopStudioApp::new_cpu_preview();
    let source = root.join("core/private_folder");
    fs::create_dir_all(source.join("src")).unwrap();
    fs::write(
        source.join("Cargo.toml"),
        "[package]\nname=\"private_folder\"\nversion=\"0.1.0\"\n",
    )
    .unwrap();
    fs::write(source.join("src/lib.rs"), "// private_source\n").unwrap();
    let dev = &mut app.workspace.interactive.dev;
    assert_eq!(dev.scan_workspace(root).unwrap(), 1);
    let idx = dev.files.iter().position(|f| f == "src/lib.rs").unwrap();
    dev.select_file(idx, root);
    for ch in "private_edit".chars() {
        dev.insert_char(ch);
    }
    dev.select_file(0, root);

    app.select_studio(StudioId::Dcc);
    app.run_script_text("model_new\nmodel_set width 6.5\nmodel_hide")
        .unwrap();
    app.run_script_text(MATERIAL).unwrap();
    app.run_script_text(
        "graph_new kind=math
         math_graph_add math.constant 12
         math_graph_export private_sum 0
         math_graph_save",
    )
    .unwrap();
    let mut profiles = AssetGenProfileStore::offline_default();
    profiles.providers[0].display_name = "private_profile".into();
    app.apply_asset_gen_profiles(profiles).unwrap();
    app.set_project_doc("future_doc", "private_unknown".into())
        .unwrap();

    app.select_studio(StudioId::Audio);
    app.open_daw_workspace()
        .unwrap()
        .record_audio_take("private_take", Time(0), &[[12345, -6789]; 96])
        .unwrap();
    app.workspace.interactive.audio.bpm = 138.0;
    app.workspace.interactive.audio.track_muted[2] = true;
    app.workspace.interactive.audio.steps[2] = [true; 16];
    app.workspace.interactive.media.playhead_sec = 9.0;
    app.workspace.interactive.cad.fillet_r_m = 0.02;
    app.workspace.interactive.geo.elevation_scale = 22.0;
    app.save_project_as(path).unwrap();
}

fn assert_settings_only(path: &Path) {
    let text = fs::read_to_string(path).unwrap();
    let session = StudioSessionData::from_text(&text).unwrap();
    assert_eq!(session.studio_docs().count(), 0);
    assert!(session.is_settings_only());
    assert_eq!(session.audio_bpm, 138.0);
    let defaults = StudioSessionData::from_text("BSSESSION 1\n").unwrap();
    assert_eq!(session.cad_fillet_r_m, defaults.cad_fillet_r_m);
    assert_eq!(session.geo_elev_scale, defaults.geo_elev_scale);
    assert_eq!(session.media_playhead_sec, defaults.media_playhead_sec);
    assert_eq!(session.audio_steps, defaults.audio_steps);
    assert_eq!(session.audio_muted, defaults.audio_muted);
    assert_eq!(session.audio_gain, defaults.audio_gain);
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("BSSESSION 1"));
    let keys: Vec<_> = lines.map(|line| line.split_once('=').unwrap().0).collect();
    assert_eq!(
        keys,
        [
            "studio",
            "biome",
            "sun",
            "cad_solid",
            "cad_fillet",
            "geo_preset",
            "geo_elev",
            "audio_bpm",
            "audio_stereo",
            "audio_muted",
            "audio_gain",
            "audio_fx",
            "audio_step_0",
            "audio_step_1",
            "audio_step_2",
            "audio_step_3",
            "media_playhead",
            "nodegraph_blend",
            "nodegraph_solid"
        ]
    );
}

fn keys(value: &JsonValue) -> String {
    value
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_manifest_keys(json: &JsonValue) {
    assert_eq!(
        keys(json),
        "asset_db_inventory assets executable invoker_executable is_authored_scene is_demo_fallback package_format scene schema_version"
    );
    assert_eq!(
        keys(json.get("executable").unwrap()),
        "file_name package_path present sha256 size_bytes"
    );
    assert_eq!(
        keys(json.get("invoker_executable").unwrap()),
        "file_name sha256 size_bytes"
    );
    let scene = json.get("scene").unwrap();
    assert_eq!(
        keys(scene),
        "biome cli_inputs entities entity_count has_heightfield imported_mesh level_name paint_stroke_count sculpt_stamp_count"
    );
    assert_eq!(
        keys(scene.get("cli_inputs").unwrap()),
        "glb level obj session"
    );
    for entity in scene.get("entities").unwrap().as_array().unwrap() {
        assert_eq!(keys(entity), "id kind name pos speed yaw");
    }
    for asset in json.get("assets").unwrap().as_array().unwrap() {
        assert_eq!(keys(asset), "fnv1a64 kind path sha256 size_bytes");
    }
    for record in json.get("asset_db_inventory").unwrap().as_array().unwrap() {
        assert_eq!(keys(record), "id kind sha256 size_bytes uri version");
    }
}

#[test]
fn saved_private_documents_stay_in_the_project_and_the_selected_glb_survives() {
    let dir = Folder::new();
    let project = dir.0.join("selected.bssession");
    save_private_project(&dir.0, &project);
    let level = dir.0.join("selected.bslevel");
    let mut authored = PlayableLevel::new("selected_level");
    authored.entities.push(LevelEntity {
        id: 1,
        kind: LevelEntityKind::PlayerSpawn,
        name: "selected_spawn".into(),
        pos: [0., 1., 0.],
        yaw: 0.,
        speed: 0.,
    });
    authored.save_to_path(&level).unwrap();
    let glb = dir.0.join("selected.glb");
    let source = glb_with_extras();
    fs::write(&glb, &source).unwrap();
    let prior = dir.0.join("private_prior.obj");
    fs::write(&prior, "v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n").unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_cli_inputs(StudioCliInputs {
        session: Some(&project),
        level: Some(&level),
        obj: Some(&prior),
        glb: Some(&glb),
        ..Default::default()
    })
    .unwrap();
    let restored = app.capture_project().unwrap().to_text();
    for marker in PRIVATE_PROJECT {
        assert!(
            restored.contains(marker),
            "fixture did not restore {marker}"
        );
    }
    assert!(
        app.daw_workspace()
            .unwrap()
            .track_names()
            .iter()
            .any(|n| n == "private_take")
    );

    // Matching bytes do not make a private database URI a game dependency.
    let db = &mut app.workspace.context.doc.db;
    db.upsert(
        "private://private_asset/model.glb",
        AssetKind::Mesh,
        source.clone(),
        Default::default(),
    );
    db.upsert(
        "private://private_asset/source",
        AssetKind::Script,
        b"unrelated".to_vec(),
        Default::default(),
    );
    let out = dir.0.join("game");
    let summary = app
        .export_portable_game_package(&out, Some(player()))
        .unwrap();
    assert_eq!(verify_portable_game_package(&out).unwrap(), 7);
    assert_settings_only(&out.join("assets/session.bssession"));
    assert!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri("private://private_asset/source")
            .is_some()
    );
    let manifest = fs::read_to_string(out.join("export_manifest.json")).unwrap();
    assert!(!manifest.contains(&sha256_hex(b"unrelated")));
    let json = parse_json(&manifest).unwrap();
    assert_manifest_keys(&json);
    let cli = json.get("scene").unwrap().get("cli_inputs").unwrap();
    assert_eq!(cli.get("obj"), Some(&JsonValue::Null));
    for (key, name) in [
        ("level", "selected.bslevel"),
        ("session", "selected.bssession"),
        ("glb", "selected.glb"),
    ] {
        assert_eq!(cli.get(key).and_then(JsonValue::as_str), Some(name));
    }

    let records = json.get("asset_db_inventory").unwrap().as_array().unwrap();
    let expected = [
        ("audio://studio/pattern_stereo.wav", "assets/soundtrack.wav"),
        ("dcc://hero/character_rig.glb", "assets/hero_character.glb"),
        (
            "exports://hero/painted_albedo.png",
            "assets/hero_albedo.png",
        ),
    ];
    assert_eq!(records.len(), expected.len());
    for (record, (uri, file)) in records.iter().zip(expected) {
        let bytes = fs::read(out.join(file)).unwrap();
        assert_eq!(record.get("uri").and_then(JsonValue::as_str), Some(uri));
        assert_eq!(
            record.get("sha256").and_then(JsonValue::as_str),
            Some(sha256_hex(&bytes).as_str())
        );
    }
    for file in [
        "PACKAGE_MANIFEST.txt",
        "export_manifest.json",
        LAUNCHER_SCRIPT_NAME,
        "assets/session.bssession",
        "assets/level.bslevel",
        "assets/hero_character.glb",
        "assets/soundtrack.wav",
        "assets/hero_albedo.png",
    ] {
        let bytes = fs::read(out.join(file)).unwrap();
        for marker in PRIVATE_PROJECT
            .iter()
            .copied()
            .chain(["private_asset", "private_prior"])
        {
            assert!(
                !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
                "{marker} in {file}"
            );
        }
    }
    assert!(fs::read(out.join(GAME_EXE_PACKAGE_NAME)).unwrap() == fs::read(player()).unwrap());
    assert_eq!(
        fs::read(out.join("assets/hero_character.glb")).unwrap(),
        source
    );
    assert!(summary.contains("extras"), "{summary}");
    let run = Command::new(out.join(GAME_EXE_PACKAGE_NAME))
        .current_dir(&out)
        .args(["--manifest", "export_manifest.json", "--smoke-frames", "8"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let report = String::from_utf8_lossy(&run.stdout);
    assert!(report.contains("manifest_verified=true"), "{report}");
    assert!(report.contains("level=selected_level"), "{report}");
    assert!(
        report.contains(&format!("glb_sha256={}", sha256_hex(&source))),
        "{report}"
    );

    fs::write(out.join("assets/session.bssession"), restored).unwrap();
    assert!(verify_portable_game_package(&out).is_err());
}

#[test]
fn packaging_still_refuses_a_draft_or_an_unapplied_material_edit() {
    let dir = Folder::new();
    let out = dir.0.join("game");
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.run_script_text("graph_new").unwrap();
    let error = app
        .export_portable_game_package(&out, Some(player()))
        .unwrap_err();
    assert!(error.contains("assign or abort the graph draft"), "{error}");
    app.run_script_text("graph_abort").unwrap();
    app.run_script_text(MATERIAL).unwrap();
    app.proc_graph.set_solid_luma(0.9).unwrap();
    let error = app
        .export_portable_game_package(&out, Some(player()))
        .unwrap_err();
    assert!(
        error.contains("uncommitted hero graph parameters"),
        "{error}"
    );
    assert!(!out.exists());
}

#[test]
fn a_mesh_name_saved_as_a_path_exports_only_the_basename() {
    let dir = Folder::new();
    let path = dir.0.join("selected.obj");
    fs::write(&path, "v 0 0 0\nv 3 0 0\nv 0 3 0\nf 1 2 3\n").unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_obj_from_path(&path).unwrap();
    let mut project = app.capture_project().unwrap();
    let mesh = project.studio_doc("imported_mesh").unwrap();
    let renamed = mesh.replace("name=selected.obj", r"name=C:\private_path\selected.obj");
    assert_ne!(renamed, mesh);
    project.set_studio_doc("imported_mesh", renamed).unwrap();
    let mut reopened = DesktopStudioApp::new_cpu_preview();
    reopened.apply_session(&project).unwrap();
    let out = dir.0.join("game");
    reopened
        .export_portable_game_package(&out, Some(player()))
        .unwrap();
    let manifest = fs::read_to_string(out.join("export_manifest.json")).unwrap();
    assert!(!manifest.contains("private_path"));
    let json = parse_json(&manifest).unwrap();
    let cli = json.get("scene").unwrap().get("cli_inputs").unwrap();
    assert_eq!(
        cli.get("obj").and_then(JsonValue::as_str),
        Some("selected.obj")
    );
    let hero = fs::read(out.join("assets/hero_character.glb")).unwrap();
    assert_eq!(import_glb_mesh_bytes(&hero).unwrap().name, "selectedobj");
}

#[test]
fn background_package_omits_a_hidden_glb_but_keeps_it_in_the_project() {
    let dir = Folder::new();
    let path = dir.0.join("private_model.glb");
    let source = glb_with_extras();
    fs::write(&path, &source).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_glb_from_path(&path).unwrap();
    app.restore_terrain_to_visbuffer();
    let saved = dir.0.join("scene.bssession");
    app.save_project_as(&saved).unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.load_session_from_path(&saved).unwrap();
    let out = dir.0.join("game");
    let job = app.start_game_package(&out, Some(player())).unwrap();
    let start = Instant::now();
    while !app.bg_pool.job_info(job).unwrap().completed {
        assert!(start.elapsed() < Duration::from_secs(240));
        std::thread::sleep(Duration::from_millis(5));
    }
    app.step_and_render().unwrap();
    assert_eq!(verify_portable_game_package(&out).unwrap(), 7);
    let manifest = fs::read_to_string(out.join("export_manifest.json")).unwrap();
    assert!(!manifest.contains("private_model"));
    assert!(!manifest.contains(&sha256_hex(&source)));
    let hero = fs::read(out.join("assets/hero_character.glb")).unwrap();
    assert_eq!(import_glb_mesh_bytes(&hero).unwrap().name, "hero_character");
    assert!(
        app.capture_project()
            .unwrap()
            .studio_doc("imported_mesh")
            .is_some()
    );
}

#[test]
fn first_painted_export_validates_its_staged_binding_and_only_publishes_on_success() {
    let dir = Folder::new();
    let out = dir.0.join("painted");
    let mut app = DesktopStudioApp::new_cpu_preview();
    let paint = &mut app.workspace.interactive.paint;
    let original = paint.pixels.clone();
    paint.begin_stroke();
    paint.paint_dab(0.25, 0.75);
    let expected = paint.pixels.clone();
    assert_ne!(expected, original);
    let source = "textures://hero/painted_albedo.png";
    let db = &app.workspace.context.doc.db;
    assert!(db.get_by_uri(source).is_none());
    let before: Vec<_> = db.records().cloned().collect();
    let missing = dir.0.join("missing-player");
    let error = app
        .export_portable_game_package(&out, Some(&missing))
        .unwrap_err();
    assert!(
        error.contains("explicit game executable not found"),
        "{error}"
    );
    assert!(!out.exists());
    assert_eq!(
        app.workspace
            .context
            .doc
            .db
            .records()
            .cloned()
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(app.workspace.interactive.paint.pixels, expected);

    app.export_portable_game_package(&out, Some(player()))
        .unwrap();
    verify_portable_game_package(&out).unwrap();
    let saved = app.workspace.context.doc.db.get_by_uri(source).unwrap();
    assert_eq!(saved.payload.as_slice(), expected.as_flattened());
    let png = fs::read(out.join("assets/hero_albedo.png")).unwrap();
    let image = vector2d::png::decode_png(&png, 4096).unwrap();
    assert_eq!((image.width, image.height), (64, 64));
    for (i, pixel) in expected.iter().enumerate() {
        assert_eq!(image.pixel(i as u32 % 64, i as u32 / 64), *pixel);
    }
    let text = fs::read_to_string(out.join("assets/session.bssession")).unwrap();
    let package = StudioSessionData::from_text(&text).unwrap();
    assert!(package.is_settings_only());
    assert_eq!(package.studio_docs().count(), 0);
}
