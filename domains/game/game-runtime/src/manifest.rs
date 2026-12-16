//! Standalone portable game package manifest verifier & loader (`broadsword-game --manifest`).
//!
//! Verifies `export_manifest.json` + SHA-256 checksums fail-closed on tamper, loads authored
//! `.bslevel`, `.glb`, `.png`, and `.wav` assets, and runs `N` gameplay/physics frames without
//! any dependency on `desktop-studio` or `broadsword-studio.exe`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use agent_api::{AgentJsonValueExt, JsonValue, parse_json};
use asset_db::{fnv1a_64, sha256_hex};
use live_link::import_glb_mesh_bytes;
use live_link::level::PlayableLevel;
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;
use mediaio::wav::decode_wav;

use crate::play::{FIXED_DT, GAME_HEIGHT, GAME_WIDTH, PlayableGame};
use crate::win32_game::{Placement, Win32GameWindow};

#[derive(Debug, Clone)]
pub struct ManifestSmokeReport {
    pub level_name: String,
    pub entity_count: usize,
    pub entity_names: Vec<String>,
    pub glb_name: String,
    pub glb_verts: usize,
    pub glb_tris: usize,
    pub glb_sha256: String,
    pub png_width: u32,
    pub png_height: u32,
    pub png_sha256: String,
    pub wav_sample_rate: u32,
    pub wav_channels: u16,
    pub wav_frames: usize,
    pub wav_sha256: String,
    pub frames: usize,
    pub dist_moved: f32,
    pub drones_moved: usize,
    pub score: usize,
    pub total_crystals: usize,
    pub distinct_hashes: usize,
    pub adaptive_tris: usize,
    pub window_backend: &'static str,
}

fn validate_pkg_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel.contains('\\')
        || rel.contains(':')
        || rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("unsafe relative path in manifest: '{rel}'"));
    }
    let mut target = PathBuf::new();
    for seg in rel.split('/') {
        target.push(seg);
    }
    Ok(target)
}

fn json_obj_field<'a>(val: &'a JsonValue, key: &str) -> Result<&'a JsonValue, String> {
    val.req_object()
        .map_err(|e| e.to_string())?
        .get(key)
        .ok_or_else(|| format!("manifest missing field '{key}'"))
}

pub fn run_manifest_smoke_session(
    manifest_path: &Path,
    frames: usize,
) -> Result<ManifestSmokeReport, String> {
    if frames == 0 {
        return Err("smoke session requires --smoke-frames >= 1".to_string());
    }
    let manifest_txt = std::fs::read_to_string(manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let root_json = parse_json(&manifest_txt)
        .map_err(|e| format!("invalid export_manifest.json: {e}"))?;

    let schema = json_obj_field(&root_json, "schema_version")?
        .req_u64()
        .map_err(|e| e.to_string())?;
    if schema != 1 {
        return Err(format!("unsupported export_manifest schema_version {schema}"));
    }

    let is_authored = json_obj_field(&root_json, "is_authored_scene")?
        .req_bool()
        .map_err(|e| e.to_string())?;
    let is_demo = json_obj_field(&root_json, "is_demo_fallback")?
        .req_bool()
        .map_err(|e| e.to_string())?;
    if is_authored == is_demo {
        return Err("export_manifest.json invariant violated: is_authored_scene == is_demo_fallback".to_string());
    }

    let exe_obj = json_obj_field(&root_json, "executable")?;
    let exe_present = json_obj_field(exe_obj, "present")?
        .req_bool()
        .map_err(|e| e.to_string())?;
    if !exe_present {
        return Err("export_manifest.json reports executable.present=false".to_string());
    }
    let exe_pkg_path = json_obj_field(exe_obj, "package_path")?
        .req_str()
        .map_err(|e| e.to_string())?;
    if exe_pkg_path != "broadsword-game.exe" && exe_pkg_path != "broadsword-game" {
        return Err(format!(
            "unexpected packaged executable '{exe_pkg_path}' (expected standalone broadsword-game)"
        ));
    }

    let scene_obj = json_obj_field(&root_json, "scene")?;
    let expected_level_name = json_obj_field(scene_obj, "level_name")?
        .req_str()
        .map_err(|e| e.to_string())?
        .to_string();
    let expected_entity_count = json_obj_field(scene_obj, "entity_count")?
        .req_usize()
        .map_err(|e| e.to_string())?;

    let pkg_root = manifest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    // Fail closed if PACKAGE_MANIFEST.txt exists and disagrees or has path traversal.
    let txt_manifest_path = pkg_root.join("PACKAGE_MANIFEST.txt");
    if txt_manifest_path.is_file() {
        let txt = std::fs::read_to_string(&txt_manifest_path)
            .map_err(|e| format!("failed to read PACKAGE_MANIFEST.txt: {e}"))?;
        let mut lines = txt.lines().map(str::trim).filter(|l| !l.is_empty());
        let header = lines
            .next()
            .ok_or_else(|| "empty PACKAGE_MANIFEST.txt".to_string())?;
        if header != "BSGAMEPKG 1" {
            return Err(format!("invalid PACKAGE_MANIFEST.txt header '{header}'"));
        }
        for line in lines {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() != 3 {
                return Err(format!("malformed PACKAGE_MANIFEST.txt line '{line}'"));
            }
            let rel_pb = validate_pkg_rel_path(parts[0])?;
            let exp_len: usize = parts[1]
                .parse()
                .map_err(|_| format!("bad length in PACKAGE_MANIFEST.txt: '{}'", parts[1]))?;
            let bytes = std::fs::read(pkg_root.join(rel_pb))
                .map_err(|e| format!("missing package entry '{}': {e}", parts[0]))?;
            if bytes.len() != exp_len {
                return Err(format!(
                    "PACKAGE_MANIFEST.txt size mismatch for '{}': expected {exp_len}, got {}",
                    parts[0],
                    bytes.len()
                ));
            }
            let got_fnv = format!("{:016x}", fnv1a_64(&bytes));
            if got_fnv != parts[2] {
                return Err(format!(
                    "PACKAGE_MANIFEST.txt fnv1a64 mismatch for '{}': expected {}, got {got_fnv}",
                    parts[0], parts[2]
                ));
            }
        }
    }

    let assets = json_obj_field(&root_json, "assets")?
        .req_array()
        .map_err(|e| e.to_string())?;

    let mut level_bytes: Option<Vec<u8>> = None;
    let mut glb_bytes_and_sha: Option<(Vec<u8>, String)> = None;
    let mut png_bytes_and_sha: Option<(Vec<u8>, String)> = None;
    let mut wav_bytes_and_sha: Option<(Vec<u8>, String)> = None;

    for entry in assets {
        let rel = json_obj_field(entry, "path")?
            .req_str()
            .map_err(|e| e.to_string())?;
        let expected_size = json_obj_field(entry, "size_bytes")?
            .req_usize()
            .map_err(|e| e.to_string())?;
        let expected_sha = json_obj_field(entry, "sha256")?
            .req_str()
            .map_err(|e| e.to_string())?;
        let expected_fnv = json_obj_field(entry, "fnv1a64")?
            .req_str()
            .map_err(|e| e.to_string())?;

        let rel_pb = validate_pkg_rel_path(rel)?;
        let full_path = pkg_root.join(rel_pb);
        let bytes = std::fs::read(&full_path)
            .map_err(|e| format!("failed to read asset '{}': {e}", full_path.display()))?;
        if bytes.len() != expected_size {
            return Err(format!(
                "size mismatch for '{rel}': expected {expected_size}, got {}",
                bytes.len()
            ));
        }
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != expected_sha {
            return Err(format!(
                "SHA-256 tamper detected for '{rel}': expected {expected_sha}, got {actual_sha}"
            ));
        }
        let actual_fnv = format!("{:016x}", fnv1a_64(&bytes));
        if actual_fnv != expected_fnv {
            return Err(format!(
                "FNV-1a tamper detected for '{rel}': expected {expected_fnv}, got {actual_fnv}"
            ));
        }

        match rel {
            "assets/level.bslevel" => level_bytes = Some(bytes),
            "assets/hero_character.glb" => glb_bytes_and_sha = Some((bytes, actual_sha)),
            "assets/hero_albedo.png" => png_bytes_and_sha = Some((bytes, actual_sha)),
            "assets/soundtrack.wav" => wav_bytes_and_sha = Some((bytes, actual_sha)),
            _ => {}
        }
    }

    let level_raw = level_bytes
        .ok_or_else(|| "export_manifest.json missing assets/level.bslevel".to_string())?;
    let level_str = std::str::from_utf8(&level_raw)
        .map_err(|e| format!("assets/level.bslevel invalid UTF-8: {e}"))?;
    let level = PlayableLevel::from_text(level_str).map_err(|e| e.to_string())?;
    if level.name != expected_level_name {
        return Err(format!(
            "level name '{}' != manifest '{}'",
            level.name, expected_level_name
        ));
    }
    if level.entities.len() != expected_entity_count {
        return Err(format!(
            "level entity count {} != manifest {}",
            level.entities.len(),
            expected_entity_count
        ));
    }

    let (glb_bytes, glb_sha256) = glb_bytes_and_sha
        .ok_or_else(|| "export_manifest.json missing assets/hero_character.glb".to_string())?;
    let decoded_glb = import_glb_mesh_bytes(&glb_bytes)?;
    if decoded_glb.positions.is_empty() || decoded_glb.indices.is_empty() {
        return Err("hero_character.glb has empty mesh geometry".to_string());
    }

    let (png_bytes, png_sha256) = png_bytes_and_sha
        .ok_or_else(|| "export_manifest.json missing assets/hero_albedo.png".to_string())?;
    let decoded_png = decode_png(&png_bytes, &DecodeLimits::standard_4k())
        .map_err(|e| format!("hero_albedo.png decode failed: {e}"))?;
    if decoded_png.width == 0 || decoded_png.height == 0 || decoded_png.data.is_empty() {
        return Err("hero_albedo.png decoded empty image".to_string());
    }

    let (wav_bytes, wav_sha256) = wav_bytes_and_sha
        .ok_or_else(|| "export_manifest.json missing assets/soundtrack.wav".to_string())?;
    let decoded_wav = decode_wav(&wav_bytes, &DecodeLimits::standard_4k())
        .map_err(|e| format!("soundtrack.wav decode failed: {e}"))?;
    let wav_frames = decoded_wav.frame_count();
    if decoded_wav.channels == 0 || decoded_wav.sample_rate == 0 || wav_frames == 0 {
        return Err("soundtrack.wav decoded empty audio".to_string());
    }

    // Run standalone gameplay & physics frames on the authored level.
    let mut game = PlayableGame::from_level(Some(&level), false);
    let mut win = Win32GameWindow::open(
        "Broadsword Game Standalone Smoke",
        GAME_WIDTH,
        GAME_HEIGHT,
        Placement::OffScreen,
    )?;
    let mut buf = vec![0_u8; GAME_WIDTH * GAME_HEIGHT * 4];
    let mut hashes = BTreeSet::new();

    for _ in 0..frames {
        let _ = win.pump();
        let mut input = game.autoplay_input();
        if !input.forward && !input.backward && !input.left && !input.right {
            input.forward = true;
        }
        game.step(&input, FIXED_DT);
        game.render_frame(&mut buf, GAME_WIDTH, GAME_HEIGHT);
        win.present_bgra(&buf, GAME_WIDTH, GAME_HEIGHT)?;
        hashes.insert(fnv1a_64(&buf));
    }

    if game.dist_moved <= 0.0 {
        return Err(format!(
            "authored level produced zero player physics motion (dist_moved={})",
            game.dist_moved
        ));
    }
    if game.last_cut.active_tris == 0 {
        return Err("adaptive_tris == 0".to_string());
    }
    if game.core_copies != 0 {
        return Err(format!("core_copies {} != 0", game.core_copies));
    }
    if hashes.is_empty() {
        return Err("no frames rendered".to_string());
    }

    let entity_names: Vec<String> = level.entities.iter().map(|e| e.name.clone()).collect();
    Ok(ManifestSmokeReport {
        level_name: level.name,
        entity_count: level.entities.len(),
        entity_names,
        glb_name: decoded_glb.name,
        glb_verts: decoded_glb.positions.len(),
        glb_tris: decoded_glb.indices.len(),
        glb_sha256,
        png_width: decoded_png.width,
        png_height: decoded_png.height,
        png_sha256,
        wav_sample_rate: decoded_wav.sample_rate,
        wav_channels: decoded_wav.channels,
        wav_frames,
        wav_sha256,
        frames,
        dist_moved: game.dist_moved,
        drones_moved: game.drones_moved_count(),
        score: game.score(),
        total_crystals: game.crystals.len(),
        distinct_hashes: hashes.len(),
        adaptive_tris: game.last_cut.active_tris,
        window_backend: win.backend_name(),
    })
}
