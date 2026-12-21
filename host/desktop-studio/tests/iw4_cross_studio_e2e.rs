//! IW4-wire: cross-studio end-to-end run of the real binaries.
//!
//! One project folder is driven by the real `broadsword-studio` binary through
//! `--script` and `--session`, and by `forge-model serve --mcp
//! --asset-gen-config` as a subprocess. Both read the same provider config file.
//!
//! 1. `forge-model` generates a PNG with the configured mock provider and saves
//!    it under its `--out` root.
//! 2. Studio (process 1) loads the same config, authors a material graph with a
//!    linked numbered-slot group, generates an image and a mesh through the
//!    asset-gen panel, applies them to the live material slot and the scene,
//!    imports the MCP-saved PNG into the material slot, builds a math graph,
//!    leaves an unlinked group in an unassigned draft, packages the game and
//!    saves the project.
//! 3. Packaging a copy that still holds the draft is refused.
//! 4. Studio (process 2) reopens the project: the draft, provider profile, math
//!    graph, linked group and painted texture all come back. It delivers a
//!    mixed-audio UHD movie (checked here with `ffprobe`), aborts the draft and
//!    saves the project.
//! 5. Studio (process 3) packages the saved project with `--package-game`.
//! 6. Editing a linked group on disk is reported as stale until `graph_reload`.
//! 7. A CAD length edit re-solves FEM and the headless `--engineering` binary
//!    reports the new geometry revision.
//!
//! `forge-model` and `broadsword-game` are taken from beside `broadsword-studio`
//! in the target directory and built there first when missing.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use desktop_studio::engineering_project::{EngineeringProject, StudySpec, Support};
use desktop_studio::material_graph_session::restore_optional_draft;
use desktop_studio::media_delivery::deliver::{DeliveryManifest, resolve_ffprobe_for_ffmpeg};
use desktop_studio::{StudioSessionData, verify_portable_game_package};
use foundation::json::{JsonValue, parse_json, to_json_compact};
use foundation::sha256::sha256_hex;
use game_runtime::win32_game::InputState;
use live_link::level::{LevelEntity, LevelEntityKind};
use live_link::{MaterialSpec, PlayableLevel, import_glb_mesh_bytes};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");
const PROVIDER: &str = "studio_mock";
/// Default hero paint canvas edge.
const CANVAS: usize = 64;

/// Fresh directory under the canonical temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = base.join(format!(
            "forge-iw4-wire-{tag}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn arg(&self, name: &str) -> String {
        self.path(name)
            .to_str()
            .expect("utf-8 temp path")
            .to_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Path of workspace binary `bin` (from `package`) beside `broadsword-studio`,
/// building it into the same target directory first if it is missing, as the
/// other packaging suites do for `broadsword-game`.
fn workspace_bin(package: &str, bin: &str) -> PathBuf {
    let studio = Path::new(STUDIO_BIN);
    let path = studio.with_file_name(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
    if path.is_file() {
        return path;
    }
    let profile_dir = studio.parent().expect("binary directory");
    let release = profile_dir.file_name().is_some_and(|n| n == "release");
    let target_dir = profile_dir.parent().expect("target directory");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(&workspace)
        .args([
            "build",
            "--locked",
            "--offline",
            "-p",
            package,
            "--bin",
            bin,
        ])
        .env("CARGO_TARGET_DIR", target_dir);
    if release {
        cmd.arg("--release");
    }
    let out = cmd.output().expect("spawn cargo build");
    assert!(
        out.status.success() && path.is_file(),
        "cargo build -p {package} --bin {bin} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    path
}

fn ok(out: &Output, context: &str) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{context}: status {:?}\nstdout={stdout}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn studio(cwd: &Path, args: &[&str], context: &str) -> String {
    let out = Command::new(STUDIO_BIN)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("spawn broadsword-studio");
    ok(&out, context)
}

/// Value of the last `key=` query printed by `--script` (`queries=[k=v,...]`).
/// Only used for keys whose values contain no commas.
fn query<'a>(stdout: &'a str, key: &str) -> &'a str {
    let start = stdout.find("queries=[").expect("queries=[...] in stdout") + "queries=[".len();
    let inside = &stdout[start..stdout.rfind(']').expect("closing ]")];
    let mut found = None;
    for (prefix_len, needle) in [(0, format!("{key}=")), (1, format!(",{key}="))] {
        let mut from = 0;
        while let Some(pos) = inside[from..].find(&needle) {
            let at = from + pos;
            if prefix_len == 1 || at == 0 {
                let value_start = at + needle.len();
                let tail = &inside[value_start..];
                let value = &tail[..tail.find(',').unwrap_or(tail.len())];
                if found.is_none_or(|(p, _)| p < at) {
                    found = Some((at, value));
                }
            }
            from = at + 1;
        }
    }
    found
        .unwrap_or_else(|| panic!("query {key:?} missing in:\n{stdout}"))
        .1
}

/// `k1=v1;k2=v2` fields of a summary reply.
fn fields(reply: &str) -> BTreeMap<&str, &str> {
    reply
        .split(';')
        .filter_map(|kv| kv.split_once('='))
        .collect()
}

fn rgba_pixels(png: &[u8]) -> (usize, usize, Vec<[u8; 4]>) {
    let decoded = decode_png_raw(png, &DecodeLimits::standard_4k()).expect("decode PNG");
    assert_eq!(decoded.bit_depth, 8, "expected 8-bit PNG");
    let pixels = match decoded.color_type {
        PngColorType::Rgba => decoded.data.as_chunks::<4>().0.to_vec(),
        PngColorType::Rgb => decoded
            .data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|[r, g, b]| [*r, *g, *b, 255])
            .collect(),
        other => panic!("unexpected PNG color type {other:?}"),
    };
    (decoded.width as usize, decoded.height as usize, pixels)
}

/// What the hero canvas holds after a generated PNG is applied to its color slot.
fn expected_canvas_sha(png: &[u8]) -> String {
    let (w, h, src) = rgba_pixels(png);
    let mut out = Vec::with_capacity(CANVAS * CANVAS * 4);
    for y in 0..CANVAS {
        for x in 0..CANVAS {
            out.extend_from_slice(&src[(y * h / CANVAS) * w + x * w / CANVAS]);
        }
    }
    sha256_hex(&out)
}

fn single_file_with_ext(dir: &Path, ext: &str) -> PathBuf {
    let hits: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "expected one .{ext} in {}: {hits:?}",
        dir.display()
    );
    hits.into_iter().next().unwrap()
}

fn provider_config() -> String {
    format!(
        r#"{{
  "schema": 1,
  "active": "{PROVIDER}",
  "fallback": "strict",
  "providers": [
    {{ "id": "{PROVIDER}", "display_name": "Studio Mock", "kind": "mock" }},
    {{ "id": "offline", "display_name": "Offline", "kind": "offline" }}
  ]
}}"#
    )
}

/// Runs `forge-model serve --mcp --asset-gen-config` and returns the
/// `structuredContent` of an `asset_gen generate_image` call that saved
/// `tex/mcp_panel.png` under `out`.
fn mcp_generate(config: &Path, out: &Path) -> JsonValue {
    let requests = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#
            .to_owned(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"asset_gen","arguments":{"op":"health"}}}"#
            .to_owned(),
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"asset_gen","arguments":{"op":"generate_image","prompt":"weathered bronze plate","width":48,"height":40,"seed":21,"save_rel_path":"tex/mcp_panel.png"}}}"#
            .to_owned(),
    ];
    let mut child = Command::new(workspace_bin("agent-model", "forge-model"))
        .args(["serve", "--mcp", "--asset-gen-config"])
        .arg(config)
        .args(["--grant", "read_only,scene_mutate", "--out"])
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn forge-model serve --mcp");
    {
        let mut stdin = child.stdin.take().unwrap();
        for line in &requests {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    let stdout = ok(&output, "forge-model serve --mcp");
    let replies: Vec<JsonValue> = stdout.lines().map(|l| parse_json(l).unwrap()).collect();
    assert_eq!(replies.len(), 3, "{stdout}");
    let health = replies[1]
        .get("result")
        .and_then(|r| r.get("structuredContent"))
        .expect("health result");
    assert_eq!(
        health.get("active_provider_id").and_then(JsonValue::as_str),
        Some(PROVIDER),
        "forge-model must use the --asset-gen-config provider: {stdout}"
    );
    let result = replies[2].get("result").expect("generate result");
    assert_eq!(
        result.get("isError"),
        Some(&JsonValue::Bool(false)),
        "{stdout}"
    );
    let content = result
        .get("structuredContent")
        .expect("structuredContent")
        .clone();
    assert_eq!(
        content.get("provider_id").and_then(JsonValue::as_str),
        Some(PROVIDER)
    );
    content
}

fn engineering_spec(length_mm: f64) -> StudySpec {
    StudySpec {
        dims_mm: [length_mm, 80., 120.],
        material: MaterialSpec::aluminum_6061(),
        load_kn: 0.75,
        support: Support::Cantilever,
    }
}

fn engineering_scene() -> PlayableLevel {
    let mut level = PlayableLevel::new("Wire bay");
    level.player_spawn = [0., 0., 5.];
    for (id, kind, pos) in [
        (1, LevelEntityKind::PlayerSpawn, level.player_spawn),
        (2, LevelEntityKind::Crystal, [2., 0., -7.]),
    ] {
        level.entities.push(LevelEntity {
            id,
            name: format!("Marker{id}"),
            kind,
            pos,
            yaw: 0.,
            speed: 0.,
        });
    }
    level
}

#[test]
fn asset_gen_material_math_media_cad_and_game_round_trip_through_real_binaries() {
    workspace_bin("game-runtime", "broadsword-game");
    let dir = Scratch::new("cross-studio");
    let root = &dir.0;
    let config = dir.path("asset_gen.json");
    fs::write(&config, provider_config()).unwrap();

    // ---- forge-model MCP server saves an artifact with the same provider config.
    let mcp_out = dir.path("mcp_out");
    fs::create_dir_all(&mcp_out).unwrap();
    let mcp_result = mcp_generate(&config, &mcp_out);
    let mcp_artifact = &mcp_result
        .get("artifacts")
        .and_then(JsonValue::as_array)
        .unwrap()[0];
    let mcp_png_path = PathBuf::from(
        mcp_artifact
            .get("saved_path")
            .and_then(JsonValue::as_str)
            .unwrap(),
    );
    let mcp_png = fs::read(&mcp_png_path).unwrap();
    assert!(
        mcp_png_path.starts_with(&mcp_out),
        "{}",
        mcp_png_path.display()
    );
    fs::write(
        dir.path("mcp_result.json"),
        to_json_compact(&mcp_result).unwrap(),
    )
    .unwrap();

    // ---- Studio process 1: author everything in one project and save it.
    let project = dir.arg("wire.bssession");
    let author = format!(
        "graph_library_dir {root}
asset_gen_config {config}
query asset_gen
graph_new
graph_add image.solid 0 0 0.25
graph_add image.invert 200 0
graph_connect 0 1 a
graph_slot_save_linked 3 0 1
graph_abort
graph_new
graph_add image.solid 0 0 0.1
graph_add image.blend 400 0 1.0
graph_connect 0 1 a
graph_slot_insert_linked 3
graph_connect 2 1 b
graph_assign 1 0
asset_gen_generate 32 32 7 brushed steel panel
asset_gen_import last 0 material_texture
asset_gen_apply_material last base_color
asset_gen_to_3d last obj
asset_gen_poll
asset_gen_import last 0 dcc_scene
asset_gen_apply_scene last
asset_gen_import_saved {mcp_out} {result} 0 material_texture
asset_gen_apply_material last base_color
asset_gen_apply_material last roughness
graph_new kind=math
math_graph_add math.constant 2.5
math_graph_add math.constant 4
math_graph_add math.multiply
math_graph_connect 0 2 a
math_graph_connect 1 2 b
math_graph_export area 2
math_graph_eval
math_graph_save
graph_kinds
package_game {pkg}
graph_new
graph_slot_insert_linked 3
graph_group_unlink 0
query asset_gen
project_save_as {project}
",
        root = root.display(),
        config = config.display(),
        mcp_out = mcp_out.display(),
        result = dir.arg("mcp_result.json"),
        pkg = dir.arg("pkg_live"),
    );
    fs::write(dir.path("author.bs"), &author).unwrap();
    let out1 = studio(root, &["--script", "author.bs"], "process 1 author");

    let configured = fields(query(&out1, "asset_gen_config"));
    assert_eq!(configured["active"], PROVIDER, "{out1}");
    assert_eq!(configured["providers"], "2");
    assert_eq!(query(&out1, "graph_slot_save_linked"), "material-03");
    assert_eq!(query(&out1, "graph_slot_insert_linked"), "0", "{out1}");
    let last_apply = fields(query(&out1, "asset_gen_apply_material"));
    assert_eq!(
        last_apply["slot"], "roughness",
        "last apply is the data slot"
    );
    assert!(
        query(&out1, "asset_gen_apply_scene").contains("format=obj"),
        "{out1}"
    );
    assert_eq!(query(&out1, "math_graph_eval"), "area:10");
    assert_eq!(query(&out1, "math_graph_save"), "math_graph");
    assert_eq!(
        query(&out1, "graph_kinds"),
        "image:8;math:9;audio:unsupported;geometry:unsupported"
    );
    assert!(!query(&out1, "graph_group_unlink").is_empty(), "{out1}");
    let summary1 = fields(query(&out1, "asset_gen"));
    assert_eq!(summary1["active"], PROVIDER);
    assert_eq!(summary1["jobs"], "2", "image + mesh jobs: {out1}");
    assert_eq!(summary1["imported"], "3");
    // The MCP-saved PNG was applied last to the base color slot.
    let canvas = summary1["canvas_sha256"].to_owned();
    assert_eq!(canvas, expected_canvas_sha(&mcp_png));

    // The live game package carries the applied texture and the generated mesh.
    let pkg_live = dir.path("pkg_live");
    verify_portable_game_package(&pkg_live).expect("live game package verifies");
    let staged_obj = single_file_with_ext(&dir.path("asset_gen").join("dcc_scene"), "obj");
    let obj_text = fs::read_to_string(&staged_obj).unwrap();
    let obj_vertices = obj_text.lines().filter(|l| l.starts_with("v ")).count();
    let packaged =
        import_glb_mesh_bytes(&fs::read(pkg_live.join("assets/hero_character.glb")).unwrap())
            .expect("packaged hero mesh decodes");
    assert_eq!(
        packaged.positions.len(),
        obj_vertices,
        "packaged mesh must be the generated OBJ"
    );
    // One triangle per OBJ face.
    assert_eq!(
        packaged.indices.len(),
        obj_text.lines().filter(|l| l.starts_with("f ")).count()
    );
    let (w, h, hero) = rgba_pixels(&fs::read(pkg_live.join("assets/hero_albedo.png")).unwrap());
    assert_eq!((w, h), (CANVAS, CANVAS));
    assert_eq!(sha256_hex(hero.as_flattened()), canvas);

    // Saved project: linked slot reference, unassigned draft, profiles, math graph.
    let saved = fs::read_to_string(&project).unwrap();
    assert!(saved.contains("asset/material-03.bsg"), "linked group lost");
    let (data, draft) = restore_optional_draft(&saved, root).expect("saved project validates");
    let draft = draft.expect("unassigned draft saved with the project");
    let draft_text = draft.write().unwrap();
    assert!(
        !draft_text.contains("asset/"),
        "unlinked copy must be inline: {draft_text}"
    );
    assert!(draft_text.contains("image.invert"), "{draft_text}");
    let profiles = data
        .studio_doc("asset_gen_profiles")
        .expect("profiles saved");
    assert!(profiles.contains(PROVIDER), "{profiles}");
    assert!(
        data.studio_doc("math_graph")
            .is_some_and(|g| g.contains("math.multiply"))
    );
    StudioSessionData::from_text_in(&saved, root).expect("session parses");

    // A game package never ships an editor draft: packaging the draft copy is refused.
    let draft_copy = dir.path("wire_draft.bssession");
    fs::copy(&project, &draft_copy).unwrap();
    let refused = Command::new(STUDIO_BIN)
        .current_dir(root)
        .args(["--session", draft_copy.to_str().unwrap(), "--package-game"])
        .arg(dir.path("pkg_refused"))
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("assign or abort the graph draft"),
        "{stderr}"
    );

    // ---- Studio process 2: reopen, verify, deliver the mixed 4K movie, and
    // save the project again without the draft.
    let movie = dir.path("delivery.mp4");
    let verify = format!(
        "query asset_gen
graph_abort
graph_reload
math_graph_open
math_graph_eval
media_deliver {movie} 0 24
project_save
",
        movie = movie.display()
    );
    fs::write(dir.path("verify.bs"), &verify).unwrap();
    let out2 = studio(
        root,
        &["--session", &project, "--script", "verify.bs"],
        "process 2 reopen",
    );
    let summary2 = fields(query(&out2, "asset_gen"));
    assert_eq!(
        summary2["active"], PROVIDER,
        "profiles must reopen with the project"
    );
    assert_eq!(summary2["providers"], "2");
    assert_eq!(
        summary2["canvas_sha256"], canvas,
        "applied texture must persist"
    );
    assert_eq!(query(&out2, "math_graph_eval"), "area:10");

    let delivered = fields(query(&out2, "media_deliver"));
    assert_eq!(delivered["frames"], "24");
    assert_eq!(delivered["size"], "3840x2160");
    assert_eq!(delivered["video"], "h264");
    assert_eq!(delivered["audio"], "aac");
    assert_eq!(delivered["samples"], "48000");
    assert_eq!(delivered["av_equal"], "true");
    let bytes = fs::read(&movie).unwrap();
    assert_eq!(delivered["sha256"], sha256_hex(&bytes));
    let manifest = DeliveryManifest::from_json_str(
        &fs::read_to_string(dir.path("delivery.manifest.json")).unwrap(),
    )
    .expect("delivery manifest");
    assert_eq!(manifest.sha256_hex, sha256_hex(&bytes));

    // Independent ffprobe check: one UHD H.264 stream and one stereo AAC stream.
    let ffmpeg = desktop_studio::resolve_studio_ffmpeg().expect("staged LGPL ffmpeg");
    let ffprobe = resolve_ffprobe_for_ffmpeg(&ffmpeg).expect("staged ffprobe");
    let probe = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name,width,height,channels",
            "-of",
            "csv=p=0",
        ])
        .arg(&movie)
        .output()
        .unwrap();
    let streams = ok(&probe, "ffprobe delivery");
    let mut lines: Vec<&str> = streams
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.sort_unstable();
    assert_eq!(lines.len(), 2, "{streams}");
    assert!(lines[0].starts_with("aac,audio"), "{streams}");
    assert!(lines[0].ends_with(",2"), "stereo audio: {streams}");
    assert!(lines[1].starts_with("h264,video,3840,2160"), "{streams}");

    let resaved = fs::read_to_string(&project).unwrap();
    let (_, no_draft) = restore_optional_draft(&resaved, root).unwrap();
    assert!(
        no_draft.is_none(),
        "graph_abort + project_save drops the draft"
    );

    // ---- Studio process 3: package the reopened project as a game.
    let pkg = dir.path("pkg_session");
    let out3 = studio(
        root,
        &[
            "--session",
            &project,
            "--package-game",
            pkg.to_str().unwrap(),
        ],
        "process 3 --package-game",
    );
    assert!(out3.contains("game_pkg_ok"), "{out3}");
    verify_portable_game_package(&pkg).expect("session game package verifies");
    let (_, _, hero2) = rgba_pixels(&fs::read(pkg.join("assets/hero_albedo.png")).unwrap());
    assert_eq!(sha256_hex(hero2.as_flattened()), canvas);

    // ---- Linked-group staleness: editing the slot asset on disk is reported
    // for the instance node, and `graph_reload` clears it.
    let mut app = desktop_studio::DesktopStudioApp::new_cpu_preview();
    let scan = app
        .run_script_text(&format!(
            "graph_library_dir {}\ngraph_new\ngraph_slot_insert_linked 3\ngraph_linked_scan\ngraph_linked_stale",
            root.display()
        ))
        .unwrap()
        .queries;
    let reply = |key: &str, queries: &[(String, String)]| {
        queries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    assert_eq!(reply("graph_linked_scan", &scan), "instances=1;assets=1");
    assert_eq!(reply("graph_linked_stale", &scan), "stale=none");
    let slot_file = dir.path("material-03.bsg");
    let slot_text = fs::read_to_string(&slot_file).unwrap();
    let edited = slot_text.replace("value=0.25", "value=0.85");
    assert_ne!(edited, slot_text);
    fs::write(&slot_file, edited).unwrap();
    let stale = app.run_script_text("graph_linked_stale").unwrap().queries;
    assert_eq!(
        reply("graph_linked_stale", &stale),
        "stale=material-03.bsg;nodes=0"
    );
    let fresh = app
        .run_script_text("graph_reload\ngraph_linked_scan\ngraph_linked_stale")
        .unwrap()
        .queries;
    assert_eq!(reply("graph_linked_stale", &fresh), "stale=none");

    // ---- CAD -> FEM -> game revision round trip through the headless binary.
    let mut eng = EngineeringProject::new(
        "rail",
        engineering_spec(1000.),
        &engineering_scene(),
        [0.5, 1.8, 1.25],
        12.96,
    )
    .unwrap();
    let rev0 = eng.geometry_revision();
    eng.step(&InputState::default()).unwrap();
    eng.revise(engineering_spec(1400.)).unwrap();
    let rev1 = eng.geometry_revision();
    assert!(rev1 > rev0, "geometry revision must advance");
    let rail = dir.path("rail.bs");
    eng.save_new(&rail).unwrap();
    let reopened = EngineeringProject::open(&rail).unwrap();
    assert_eq!(reopened.geometry_revision(), rev1);
    assert_eq!(reopened.fem_bytes(), eng.fem_bytes());
    let out4 = studio(
        root,
        &["--engineering", rail.to_str().unwrap(), "--headless"],
        "--engineering --headless",
    );
    assert!(
        out4.contains(&format!("geometry_revision={rev1}")),
        "{out4}"
    );
    assert!(
        out4.contains(&format!("fem_sha256={}", sha256_hex(eng.fem_bytes()))),
        "{out4}"
    );
}
