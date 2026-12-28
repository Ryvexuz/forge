//! Real-binary multi-studio CLI and project-lifecycle end-to-end tests.
//!
//! Exercises the compiled `broadsword-studio` binary (`env!("CARGO_BIN_EXE_broadsword-studio")`)
//! headlessly across:
//! 1. Multi-studio session persistence across two separate CLI processes (`--session` + `--script`).
//! 2. `--export-deliverables --session` writing valid, non-empty deliverables across studios.
//! 3. Corrupt and missing `--session` fail-closed CLI behavior without destroying files on disk.
//! 4. Multi-studio cross-run idempotency preserving prior studio state across incremental CLI edits.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use desktop_studio::session::StudioSessionData;
use desktop_studio::studio_shell::{AudioMasterFx, StudioMode};
use desktop_studio::DesktopStudioApp;
use eda_pcb::{parse_excellon, parse_gerber_rs274x};
use live_link::PlayableLevel;
use live_link::level::LevelBiome;
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};
use scene::gltf::import_glb;

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory under `std::env::temp_dir()`, removed unconditionally on drop.
struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_nanos();
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "broadsword-iw2f-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(cwd: &Path, args: &[&str]) -> Output {
    Command::new(STUDIO_BIN)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("spawn broadsword-studio")
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).expect("write script file");
    path
}

fn assert_cli_ok(out: &Output, context: &str) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{context}: expected success, got status={:?}\nstdout={stdout}\nstderr={stderr}",
        out.status.code()
    );
    stdout
}

fn assert_cli_err_no_panic(out: &Output, expected_stderr_substr: &str, context: &str) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "{context}: expected non-zero exit\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        !stderr.contains("panicked at") && !stderr.contains("thread 'main'"),
        "{context}: CLI panicked instead of failing cleanly\nstderr={stderr}"
    );
    assert!(
        stderr.contains(expected_stderr_substr),
        "{context}: expected stderr containing {expected_stderr_substr:?}, got:\n{stderr}"
    );
}

/// Extract a single `key=value` entry from `queries=[k1=v1,k2=v2,...]` printed by `--script`.
fn parse_script_query<'a>(stdout: &'a str, key: &str) -> &'a str {
    let start = stdout
        .find("queries=[")
        .unwrap_or_else(|| panic!("missing queries=[...] in stdout:\n{stdout}"))
        + "queries=[".len();
    let rest = &stdout[start..];
    let end = rest
        .rfind(']')
        .unwrap_or_else(|| panic!("unterminated queries=[...] in stdout:\n{stdout}"));
    let inside = &rest[..end];
    let needle = format!("{key}=");
    // Query values (e.g. graph summaries) may contain commas or newlines, so split on known prefixes
    // or match exact single-line tokens by scanning carefully.
    if let Some(pos) = inside.find(&needle) {
        let val_start = pos + needle.len();
        let tail = &inside[val_start..];
        let next_key_pos = [
            ",mode=",
            ",theme=",
            ",biome=",
            ",audio_fx=",
            ",nodegraph=",
            ",graph=",
            ",model=",
            ",project=",
            ",core_copies=",
            ",asset_count=",
            ",asset_version ",
        ]
        .iter()
        .filter_map(|sep| tail.find(sep))
        .min()
        .unwrap_or(tail.len());
        &tail[..next_key_pos]
    } else {
        panic!("query key {key:?} not found in stdout:\n{stdout}");
    }
}

/// Expected RGB tint for the authored procedural graph:
///   0: image.gradient (x / 64 + 1 / 128)
///   1: image.solid(solid)
///   2: image.invert(0)
///   3: image.blend(a=2, b=1, factor=0.5)  =>  0.5 * (1 - x) + 0.5 * solid
fn expected_rgb_for_graph_luma(luma: f32) -> [u8; 3] {
    let s = luma.clamp(0.0, 1.0);
    [(24., 235.), (28., 140.), (36., 52.)]
        .map(|(offset, tint)| (offset + s * tint * 0.92).round().clamp(0.0, 255.0) as u8)
}

fn assert_material_rgba64_matches_graph(rgba: &[u8], solid: f32, context: &str) {
    assert_eq!(rgba.len(), 64 * 64 * 4, "{context}: expected 64x64 RGBA");
    for i in 0..4096 {
        let x = (i % 64) as f32 / 64.0 + 1.0 / 128.0;
        let luma = 0.5 * (1.0 - x) + 0.5 * solid;
        let expected = expected_rgb_for_graph_luma(luma);
        assert_eq!(
            &rgba[i * 4..i * 4 + 3],
            &expected,
            "{context}: pixel {i} mismatch for solid={solid}"
        );
        assert_eq!(rgba[i * 4 + 3], 255, "{context}: alpha mismatch at pixel {i}");
    }
}

fn author_material_script(solid: f32) -> String {
    format!(
        "graph_new\n\
         graph_add image.gradient 0 0\n\
         graph_add image.solid 0 80 {solid:.2}\n\
         graph_add image.invert 150 0\n\
         graph_add image.blend 150 80 0.5\n\
         graph_connect 0 2 a\n\
         graph_connect 2 3 a\n\
         graph_connect 1 3 b\n\
         graph_assign 3 1\n"
    )
}

fn fresh_headless_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new();
    app.paused = true;
    app.hero_anim_playing = false;
    app.use_gpu_two_pass = false;
    app
}

fn find_single_file_with_ext(dir: &Path, ext: &str) -> PathBuf {
    let matches: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().and_then(|s| s.to_str()) == Some(ext))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly 1 .{ext} file in {}, found {matches:?}",
        dir.display()
    );
    matches[0].clone()
}

#[test]
fn multi_studio_session_persists_across_cli_processes() {
    let tmp = TempDirGuard::new("persist");
    let dir = tmp.path();
    let session_name = "multi_studio.bssession";
    let session_path = dir.join(session_name);

    // Process 1: author across Material/Image, Audio, Biome/World, and DCC/Model studios,
    // then switch back to Paint and save via `project_save_as`.
    let author_script = format!(
        "{}\
         set_audio_fx warm\n\
         set_biome volcanic\n\
         switch_mode model\n\
         model_new\n\
         model_set width 6.5\n\
         model_set floors 2\n\
         query model\n\
         switch_mode paint\n\
         project_save_as {session_name}\n\
         query mode\n\
         query biome\n\
         query audio_fx\n\
         query graph\n\
         query project\n",
        author_material_script(0.25)
    );
    write_script(dir, "author.bs", &author_script);
    let out1 = run_cli(dir, &["--script", "author.bs"]);
    let stdout1 = assert_cli_ok(&out1, "process 1 author");
    assert!(stdout1.contains("core_copies=0"), "{stdout1}");
    assert!(session_path.is_file(), "session file was not created");

    let model_p1 = parse_script_query(&stdout1, "model");
    let graph_p1 = parse_script_query(&stdout1, "graph");
    assert!(graph_p1.contains("0.25"), "missing solid=0.25 in {graph_p1}");
    assert_eq!(parse_script_query(&stdout1, "mode"), "paint");
    assert_eq!(parse_script_query(&stdout1, "biome"), "volcanic");
    assert_eq!(parse_script_query(&stdout1, "audio_fx"), "warm");

    // Verify saved file parses cleanly on disk with expected cross-studio fields.
    let raw_saved = fs::read_to_string(&session_path).expect("read saved session");
    let parsed = StudioSessionData::from_text(&raw_saved).expect("parse saved session");
    assert_eq!(parsed.biome, LevelBiome::Volcanic);
    assert_eq!(parsed.audio_fx, AudioMasterFx::WarmDrive);

    // Process 2: fresh CLI binary reloads `--session` and queries every studio.
    let verify_script = "\
        query mode\n\
        query biome\n\
        query audio_fx\n\
        query graph\n\
        query project\n\
        switch_mode model\n\
        query model\n";
    write_script(dir, "verify.bs", verify_script);
    let out2 = run_cli(dir, &["--session", session_name, "--script", "verify.bs"]);
    let stdout2 = assert_cli_ok(&out2, "process 2 reload");
    assert!(stdout2.contains("core_copies=0"), "{stdout2}");
    assert_eq!(parse_script_query(&stdout2, "mode"), "paint");
    assert_eq!(parse_script_query(&stdout2, "biome"), "volcanic");
    assert_eq!(parse_script_query(&stdout2, "audio_fx"), "warm");
    assert_eq!(parse_script_query(&stdout2, "graph"), graph_p1);
    assert_eq!(parse_script_query(&stdout2, "model"), model_p1);
    assert!(
        parse_script_query(&stdout2, "project").contains(session_name),
        "unexpected project query in:\n{stdout2}"
    );

    // Cross-check in headless DesktopStudioApp that loaded cross-studio state matches.
    let mut app = fresh_headless_app();
    app.load_session_from_path(&session_path)
        .expect("load session in DesktopStudioApp");
    assert_eq!(app.workspace.active_mode, StudioMode::Paint);
    assert_eq!(app.active_biome, LevelBiome::Volcanic);
    assert_eq!(app.workspace.interactive.audio.master_fx, AudioMasterFx::WarmDrive);
    assert_eq!(app.workspace.context.core_copies, 0);
}

#[test]
fn cli_export_deliverables_writes_valid_multi_studio_bundle() {
    let tmp = TempDirGuard::new("deliverables");
    let dir = tmp.path();
    let session_name = "deliverables_src.bssession";
    let session_path = dir.join(session_name);
    let out_dir = dir.join("bundle");
    let solid = 0.85_f32;

    // Process 1: author a session with a distinctive procedural material, biome, and audio FX.
    let author_script = format!(
        "{}\
         set_biome forest\n\
         set_audio_fx lowpass\n\
         project_save_as {session_name}\n",
        author_material_script(solid)
    );
    write_script(dir, "author.bs", &author_script);
    let out1 = run_cli(dir, &["--script", "author.bs"]);
    assert_cli_ok(&out1, "author deliverables session");
    assert!(session_path.is_file());

    // Process 2: invoke `--session <path> --export-deliverables <out_dir>`.
    let out2 = run_cli(
        dir,
        &[
            "--session",
            session_path.to_str().expect("utf8 session path"),
            "--export-deliverables",
            out_dir.to_str().expect("utf8 out dir"),
        ],
    );
    let stdout2 = assert_cli_ok(&out2, "export-deliverables");
    assert!(stdout2.contains("deliverables:"), "{stdout2}");
    assert!(stdout2.contains("cam_gouges=0"), "{stdout2}");
    assert!(stdout2.contains("core_copies=0"), "{stdout2}");

    // 4.4 Image: 64x64 RGBA8 PNG matching the session's exact procedural material graph.
    let png_bytes = fs::read(out_dir.join("4.4-image/hero_albedo.png")).expect("read albedo png");
    let png = decode_png_raw(&png_bytes, &DecodeLimits::standard_4k()).expect("decode albedo png");
    assert_eq!(
        (png.width, png.height, png.bit_depth, png.color_type),
        (64, 64, 8, PngColorType::Rgba)
    );
    assert_material_rgba64_matches_graph(&png.data, solid, "4.4-image/hero_albedo.png");

    // 4.3 DCC: valid binary glTF 2.0 embedding the exact same painted/authored base-color PNG.
    let glb_bytes = fs::read(out_dir.join("4.3-dcc/hero_character.glb")).expect("read hero glb");
    let glb = import_glb(&glb_bytes).expect("parse hero glb");
    let prim = glb
        .meshes
        .first()
        .and_then(|m| m.primitives.first())
        .expect("hero primitive");
    let tex = prim
        .material
        .and_then(|i| glb.materials[i].base_color_texture)
        .expect("hero base_color_texture");
    let img_idx = glb.textures[tex.index].expect("base_color image index");
    let embedded = decode_png_raw(&glb.images[img_idx].data.read().unwrap(), &DecodeLimits::standard_4k())
        .expect("decode embedded GLB PNG");
    assert_eq!(embedded.data, png.data, "GLB base color != exported PNG");

    // 4.5 CAD/CAM: STEP AP214, binary STL, RS-274 G-code.
    let cad_dir = out_dir.join("4.5-cad");
    let step_txt =
        fs::read_to_string(find_single_file_with_ext(&cad_dir, "step")).expect("read STEP");
    assert!(step_txt.starts_with("ISO-10303-21;"), "bad STEP header");
    assert!(step_txt.contains("END-ISO-10303-21;"), "truncated STEP");

    let stl_bytes = fs::read(find_single_file_with_ext(&cad_dir, "stl")).expect("read STL");
    assert!(stl_bytes.len() > 84, "STL too short");
    let tri_count = u32::from_le_bytes(stl_bytes[80..84].try_into().expect("stl tri count")) as usize;
    assert!(tri_count > 0, "STL has zero triangles");
    assert_eq!(stl_bytes.len(), 84 + tri_count * 50, "STL byte length mismatch");

    let nc_txt = fs::read_to_string(find_single_file_with_ext(&cad_dir, "nc")).expect("read NC");
    assert!(!nc_txt.trim().is_empty(), "empty G-code");
    assert!(
        nc_txt.contains("G0") || nc_txt.contains("G1"),
        "G-code missing motion commands:\n{nc_txt}"
    );

    // 4.6 Media: EDL and MP4 container with `ftyp` box.
    let edl_txt = fs::read_to_string(out_dir.join("4.6-media/master.edl")).expect("read EDL");
    assert!(!edl_txt.trim().is_empty(), "empty EDL");
    let mp4_bytes = fs::read(out_dir.join("4.6-media/reel_master.mp4")).expect("read MP4");
    assert!(mp4_bytes.len() >= 12, "MP4 too short");
    assert_eq!(&mp4_bytes[4..8], b"ftyp", "MP4 missing ftyp box");

    // 4.7 Audio: valid RIFF/WAVE header with fmt chunk.
    let wav_bytes = fs::read(out_dir.join("4.7-audio/track_01_master.wav")).expect("read WAV");
    assert!(wav_bytes.len() > 44, "WAV too short");
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
    assert_eq!(&wav_bytes[12..16], b"fmt ");

    // 4.10 EDA: RS-274X Gerber and Excellon drill parsed with real workspace parsers.
    let gbr_txt = fs::read_to_string(out_dir.join("4.10-eda/ctrl_board.gbr")).expect("read Gerber");
    parse_gerber_rs274x(&gbr_txt).expect("valid RS-274X Gerber");
    let drl_txt =
        fs::read_to_string(out_dir.join("4.10-eda/ctrl_board.drl")).expect("read Excellon");
    parse_excellon(&drl_txt).expect("valid Excellon drill");

    // 4.11 Geo: SVG map and loadable BSLEVEL heightfield.
    let geo_dir = out_dir.join("4.11-geo");
    let svg_txt = fs::read_to_string(find_single_file_with_ext(&geo_dir, "svg")).expect("read SVG");
    assert!(svg_txt.contains("<svg") && svg_txt.contains("</svg>"), "invalid SVG");
    let geo_level = PlayableLevel::load_from_path(&geo_dir.join("geo_terrain.bslevel"))
        .expect("load exported geo_terrain.bslevel");
    assert!(!geo_level.name.is_empty(), "empty geo level name");
}

#[test]
fn cli_corrupt_session_fails_closed() {
    let tmp = TempDirGuard::new("corrupt");
    let dir = tmp.path();
    let noop = write_script(dir, "noop.bs", "query mode\n");

    // Create one valid baseline session so we can test checksum/payload tampering
    // with two valid biome names of equal length (`forest` -> `alpine`).
    let valid_path = dir.join("valid.bssession");
    write_script(
        dir,
        "make_valid.bs",
        &format!(
            "{}set_biome forest\nset_audio_fx warm\nproject_save_as valid.bssession\n",
            author_material_script(0.40)
        ),
    );
    let mk = run_cli(dir, &["--script", "make_valid.bs"]);
    assert_cli_ok(&mk, "create valid baseline session");
    let valid_bytes = fs::read(&valid_path).expect("read valid session bytes");

    let mut tampered_bytes = valid_bytes;
    let needle = b"biome=forest";
    let flip_idx = tampered_bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("locate biome=forest in saved session");
    tampered_bytes[flip_idx..flip_idx + needle.len()].copy_from_slice(b"biome=alpine");

    let cases: [(&str, Vec<u8>); 3] = [
        ("corrupt_garbage.bssession", b"NOT A VALID BSSESSION\x00\xff\n".to_vec()),
        ("corrupt_truncated.bssession", b"BSSESSION 6\n".to_vec()),
        ("corrupt_tampered.bssession", tampered_bytes),
    ];

    for (name, content) in cases {
        let path = dir.join(name);
        fs::write(&path, &content).expect("write corrupt session");
        let never_dir = dir.join(format!("never_{name}"));

        let script_out = run_cli(
            dir,
            &[
                "--session",
                path.to_str().expect("utf8 path"),
                "--script",
                noop.to_str().expect("utf8 path"),
            ],
        );
        assert_cli_err_no_panic(&script_out, "--session", &format!("--script {name}"));

        let export_out = run_cli(
            dir,
            &[
                "--session",
                path.to_str().expect("utf8 path"),
                "--export-deliverables",
                never_dir.to_str().expect("utf8 path"),
            ],
        );
        assert_cli_err_no_panic(&export_out, "--session", &format!("--export-deliverables {name}"));
        assert!(!never_dir.exists(), "{name}: export dir must not be created on error");
        assert_eq!(
            fs::read(&path).expect("reread corrupt session"),
            content,
            "{name}: corrupt session file must not be modified or destroyed"
        );
    }
}

#[test]
fn cli_missing_session_and_conflicts_fail_closed() {
    let tmp = TempDirGuard::new("missing");
    let dir = tmp.path();
    let noop = write_script(dir, "noop.bs", "query mode\n");

    // Missing session path fails closed for both `--script` and `--export-deliverables`.
    let missing = dir.join("does_not_exist.bssession");
    let never_missing_dir = dir.join("never_missing");
    let missing_script = run_cli(
        dir,
        &[
            "--session",
            missing.to_str().expect("utf8 path"),
            "--script",
            noop.to_str().expect("utf8 path"),
        ],
    );
    assert_cli_err_no_panic(&missing_script, "no such project file", "missing --script");

    let missing_export = run_cli(
        dir,
        &[
            "--session",
            missing.to_str().expect("utf8 path"),
            "--export-deliverables",
            never_missing_dir.to_str().expect("utf8 path"),
        ],
    );
    assert_cli_err_no_panic(
        &missing_export,
        "no such project file",
        "missing --export-deliverables",
    );
    assert!(!missing.exists(), "missing session file must not be created");
    assert!(!never_missing_dir.exists(), "missing export dir must not be created");

    // Conflicting CLI modes refuse cleanly and leave the valid session untouched.
    let valid_path = dir.join("valid.bssession");
    write_script(
        dir,
        "make_valid.bs",
        &format!(
            "{}set_biome forest\nset_audio_fx warm\nproject_save_as valid.bssession\n",
            author_material_script(0.40)
        ),
    );
    assert_cli_ok(
        &run_cli(dir, &["--script", "make_valid.bs"]),
        "create valid session for conflict test",
    );
    let valid_bytes = fs::read(&valid_path).expect("read valid session bytes");

    let never_conflict_dir = dir.join("never_conflict");
    let conflict = run_cli(
        dir,
        &[
            "--session",
            valid_path.to_str().expect("utf8 path"),
            "--script",
            noop.to_str().expect("utf8 path"),
            "--export-deliverables",
            never_conflict_dir.to_str().expect("utf8 path"),
        ],
    );
    assert_cli_err_no_panic(&conflict, "cannot be combined", "conflicting flags");
    assert!(!never_conflict_dir.exists());
    assert_eq!(
        fs::read(&valid_path).expect("reread valid session"),
        valid_bytes
    );
}

#[test]
fn multi_studio_cross_run_idempotency_preserves_prior_studios() {
    let tmp = TempDirGuard::new("idempotency");
    let dir = tmp.path();
    let session_name = "incremental.bssession";
    let session_path = dir.join(session_name);

    // Run 1: populate Material, Biome, Audio, and DCC/Model studios.
    let run1_script = format!(
        "{}\
         set_biome alpine\n\
         set_audio_fx clean\n\
         switch_mode model\n\
         model_new\n\
         model_set width 5.0\n\
         model_set floors 2\n\
         query model\n\
         project_save_as {session_name}\n",
        author_material_script(0.30)
    );
    write_script(dir, "run1.bs", &run1_script);
    let stdout1 = assert_cli_ok(&run_cli(dir, &["--script", "run1.bs"]), "run 1 initial");
    let model_initial = parse_script_query(&stdout1, "model");

    // Run 2: edit ONLY Audio studio and save back to the same session.
    write_script(dir, "run2.bs", "set_audio_fx warm\nproject_save\n");
    assert_cli_ok(
        &run_cli(dir, &["--session", session_name, "--script", "run2.bs"]),
        "run 2 audio edit",
    );

    // Run 3: edit Biome and Material node parameter and save back to the same session.
    write_script(
        dir,
        "run3.bs",
        "set_biome volcanic\ngraph_set 1 value 0.77\nproject_save\n",
    );
    assert_cli_ok(
        &run_cli(dir, &["--session", session_name, "--script", "run3.bs"]),
        "run 3 biome + material edit",
    );

    // Run 4: verify all prior edits coexist intact (Audio from run 2, Biome + Material from run 3,
    // DCC Model untouched from run 1).
    let verify_script = "\
        query audio_fx\n\
        query biome\n\
        query graph\n\
        switch_mode model\n\
        query model\n";
    write_script(dir, "run4.bs", verify_script);
    let stdout4 = assert_cli_ok(
        &run_cli(dir, &["--session", session_name, "--script", "run4.bs"]),
        "run 4 verify combined state",
    );
    assert_eq!(parse_script_query(&stdout4, "audio_fx"), "warm");
    assert_eq!(parse_script_query(&stdout4, "biome"), "volcanic");
    let graph4 = parse_script_query(&stdout4, "graph");
    assert!(graph4.contains("0.77"), "missing updated solid=0.77 in {graph4}");
    assert!(!graph4.contains("0.30"), "stale solid=0.30 still in {graph4}");
    assert_eq!(parse_script_query(&stdout4, "model"), model_initial);

    // Run 5: idempotent re-save with no edits produces an equivalent StudioSessionData.
    let before_noop =
        StudioSessionData::from_text(&fs::read_to_string(&session_path).expect("read before noop"))
            .expect("parse before noop");
    write_script(dir, "run5.bs", "query mode\nproject_save\n");
    assert_cli_ok(
        &run_cli(dir, &["--session", session_name, "--script", "run5.bs"]),
        "run 5 idempotent resave",
    );
    let after_noop =
        StudioSessionData::from_text(&fs::read_to_string(&session_path).expect("read after noop"))
            .expect("parse after noop");
    assert_eq!(after_noop, before_noop, "no-op resave altered session state");
}
