//! Standalone portable game package manifest verifier & loader (`broadsword-game --manifest`).
//!
//! Verifies `export_manifest.json` + SHA-256 checksums fail-closed on tamper, loads authored
//! `.bslevel`, `.glb`, `.png`, and `.wav` assets, and runs `N` gameplay/physics frames without
//! any dependency on `desktop-studio` or `broadsword-studio.exe`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use asset_db::{fnv1a_64, sha256_hex};
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options};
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

pub const GAME_PKG_HEADER: &str = "BSGAMEPKG 1";
pub const EXPORT_MANIFEST_SCHEMA_VERSION: u64 = 1;
pub const GAME_EXE_PACKAGE_NAME: &str = if cfg!(windows) {
    "broadsword-game.exe"
} else {
    "broadsword-game"
};
pub const LAUNCHER_SCRIPT_NAME: &str = if cfg!(windows) {
    "launch_playtest.bat"
} else {
    "launch_playtest.sh"
};

/// Packages carry the SDL3 library, with its licence. Linux needs it for the
/// window, sound and controllers, Windows for sound. Both files are present or
/// neither is.
pub const PACKAGED_SDL3: &str = if cfg!(windows) {
    WINDOWS_SDL3
} else {
    LINUX_SDL3
};
const LINUX_SDL3: &str = "libSDL3.so.0";
const WINDOWS_SDL3: &str = "SDL3.dll";
pub const PACKAGED_SDL3_LICENSE: &str = "SDL3-LICENSE.txt";

const TEXT: &str = "PACKAGE_MANIFEST.txt";
const JSON: &str = "export_manifest.json";
const LEVEL: &str = "assets/level.bslevel";
const MESH: &str = "assets/hero_character.glb";
const IMAGE: &str = "assets/hero_albedo.png";
const AUDIO: &str = "assets/soundtrack.wav";
const SESSION: &str = "assets/session.bssession";

#[derive(Clone, Copy, PartialEq, Eq)]
enum PackageUse {
    // A separately installed game can open a JSON-only scene.
    Standalone,
    // Studio exports the current platform's player and launcher together.
    Portable,
}

fn io_error(path: &Path, error: std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn check_directory(path: &Path) -> Result<(), String> {
    let meta = path.symlink_metadata().map_err(|e| io_error(path, e))?;
    if linked(&meta) || !meta.is_dir() {
        return Err(format!(
            "invalid or linked package directory {}",
            path.display()
        ));
    }
    Ok(())
}

// Missing and present-but-unusable are different for the optional text file.
// Validate directories separately before looking at any of their children.
fn read_file(path: &Path, expected_len: Option<u64>) -> Result<Option<Vec<u8>>, String> {
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error(path, e)),
        Ok(meta) => meta,
    };
    if linked(&meta) || !meta.is_file() {
        return Err(format!("invalid or linked package file {}", path.display()));
    }
    let mut file = fs::File::open(path).map_err(|e| io_error(path, e))?;
    let opened = file.metadata().map_err(|e| io_error(path, e))?;
    if !opened.is_file() || expected_len.is_some_and(|len| len != opened.len()) {
        return Err(format!("file type or size mismatch for {}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.nlink() != 1 || (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) {
            return Err(format!(
                "linked or replaced package file {}",
                path.display()
            ));
        }
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| io_error(path, e))?;
    Ok(Some(bytes))
}

fn required_file(path: &Path, expected_len: Option<u64>) -> Result<Vec<u8>, String> {
    read_file(path, expected_len)?.ok_or_else(|| format!("missing package file {}", path.display()))
}

fn string<'a>(value: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("{JSON} missing string '{key}'"))
}

fn number(value: &JsonValue, key: &str) -> Result<u64, String> {
    value
        .get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("{JSON} missing unsigned integer '{key}'"))
}

fn boolean(value: &JsonValue, key: &str) -> Result<bool, String> {
    value
        .get(key)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| format!("{JSON} missing boolean '{key}'"))
}

#[derive(PartialEq, Eq)]
struct Digest<'a> {
    size: u64,
    fnv: &'a str,
}

struct Member<'a> {
    digest: Digest<'a>,
    sha: &'a str,
}

impl Member<'_> {
    fn verify(&self, name: &str, bytes: &[u8]) -> Result<String, String> {
        self.digest.verify(name, bytes)?;
        let actual = sha256_hex(bytes);
        if actual != self.sha {
            return Err(format!(
                "sha256 mismatch for '{name}': expected {}, got {actual}",
                self.sha
            ));
        }
        Ok(actual)
    }
}

impl Digest<'_> {
    fn verify(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() as u64 != self.size {
            return Err(format!(
                "size mismatch for '{name}': expected {}, got {}",
                self.size,
                bytes.len()
            ));
        }
        if format!("{:016x}", fnv1a_64(bytes)) != self.fnv {
            return Err(format!("checksum mismatch for '{name}' (fnv1a64)"));
        }
        Ok(())
    }
}

fn text_inventory(text: &str) -> Result<BTreeMap<&str, Digest<'_>>, String> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    if lines.next().map(str::trim) != Some(GAME_PKG_HEADER) {
        return Err(format!("{TEXT} expected header '{GAME_PKG_HEADER}'"));
    }
    let mut members = BTreeMap::new();
    for line in lines {
        // Never trim a path or normalize a second spelling into a valid one.
        let mut fields = line.split('|');
        let (Some(name), Some(size), Some(fnv), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(format!("malformed {TEXT} entry '{line}'"));
        };
        let size = size
            .parse()
            .map_err(|_| format!("bad length for '{name}' in {TEXT}"))?;
        if members.insert(name, Digest { size, fnv }).is_some() {
            return Err(format!("duplicate {TEXT} member '{name}'"));
        }
    }
    Ok(members)
}

struct Inventory {
    count: usize,
    // Only retain the content the caller needs. In particular, do not reopen a
    // path after verifying it to decode or inspect different bytes.
    files: BTreeMap<String, (Vec<u8>, String)>,
}

impl Inventory {
    fn take(&mut self, name: &str) -> Result<(Vec<u8>, String), String> {
        self.files
            .remove(name)
            .ok_or_else(|| format!("{JSON} missing '{name}'"))
    }
}

fn json_inventory(
    root: &JsonValue,
    purpose: PackageUse,
) -> Result<BTreeMap<&str, Member<'_>>, String> {
    if number(root, "schema_version")? != EXPORT_MANIFEST_SCHEMA_VERSION
        || root
            .get("package_format")
            .is_some_and(|v| v.as_str() != Some(GAME_PKG_HEADER))
    {
        return Err(format!("unsupported {JSON} version or package format"));
    }
    if boolean(root, "is_authored_scene")? == boolean(root, "is_demo_fallback")? {
        return Err(format!(
            "{JSON} is_authored_scene must be !is_demo_fallback"
        ));
    }
    let exe = root.get("executable").ok_or("missing executable object")?;
    if !boolean(exe, "present")? {
        return Err(format!("{JSON} executable.present must be true"));
    }
    let player = string(exe, "package_path")?;
    let (launcher, sdl3) = match player {
        "broadsword-game" => ("launch_playtest.sh", LINUX_SDL3),
        "broadsword-game.exe" => ("launch_playtest.bat", WINDOWS_SDL3),
        _ => return Err(format!("unexpected packaged executable '{player}'")),
    };
    if purpose == PackageUse::Portable && player != GAME_EXE_PACKAGE_NAME {
        return Err(format!(
            "{JSON} executable.package_path must be {GAME_EXE_PACKAGE_NAME}"
        ));
    }

    let entries = root
        .get("assets")
        .and_then(JsonValue::as_array)
        .ok_or("missing assets array")?;
    let mut members = BTreeMap::new();

    // v1 has one canonical ASCII path per role. Checking membership before
    // filesystem access excludes case, Unicode and component aliases on every
    // platform, without interpreting foreign paths or scanning neighbors.
    for entry in entries {
        let name = string(entry, "path")?;
        let role = match name {
            LEVEL => "level",
            MESH => "mesh",
            IMAGE => "texture",
            AUDIO => "audio",
            SESSION => "session",
            TEXT => "manifest",
            rel if rel == player => "executable",
            rel if rel == launcher => "launcher",
            rel if rel == sdl3 => "library",
            PACKAGED_SDL3_LICENSE => "license",
            _ => return Err(format!("unexpected package member '{name}'")),
        };
        if entry.get("kind").is_some_and(|v| v.as_str() != Some(role)) {
            return Err(format!("wrong role for '{name}', expected '{role}'"));
        }
        let digest = Digest {
            size: number(entry, "size_bytes")?,
            fnv: string(entry, "fnv1a64")?,
        };
        let sha = string(entry, "sha256")?;
        if name == player
            && (exe
                .get("size_bytes")
                .is_some_and(|v| v.as_u64() != Some(digest.size))
                || exe.get("sha256").is_some_and(|v| v.as_str() != Some(sha)))
        {
            return Err(format!("conflicting executable metadata for '{name}'"));
        }
        if members.insert(name, Member { digest, sha }).is_some() {
            return Err(format!("duplicate {JSON} member '{name}'"));
        }
    }
    if members.contains_key(sdl3) != members.contains_key(PACKAGED_SDL3_LICENSE) {
        return Err(format!(
            "{JSON} must list {sdl3} and {PACKAGED_SDL3_LICENSE} together"
        ));
    }
    for name in [LEVEL, MESH, IMAGE, AUDIO, player, launcher] {
        let optional = purpose == PackageUse::Standalone && (name == player || name == launcher);
        if !optional && !members.contains_key(name) {
            return Err(format!("{JSON} missing '{name}'"));
        }
    }
    Ok(members)
}

fn verify(manifest_path: &Path, purpose: PackageUse) -> Result<(JsonValue, Inventory), String> {
    let dir = manifest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut parent = PathBuf::new();
    for part in dir.components() {
        parent.push(part);
        if matches!(part, std::path::Component::Normal(_)) {
            check_directory(&parent)?;
        }
    }
    let json = required_file(manifest_path, None)?;
    let options = JsonOptions {
        reject_duplicate_keys: true,
        ..JsonOptions::default()
    };
    let root = parse_json_with_options(
        std::str::from_utf8(&json).map_err(|e| e.to_string())?,
        options,
    )
    .map_err(|e| format!("invalid {JSON}: {e}"))?;
    let mut members = json_inventory(&root, purpose)?;

    let text = read_file(&dir.join(TEXT), None)?;
    if purpose == PackageUse::Portable && text.is_none() {
        return Err(format!("missing {TEXT}"));
    }
    let mut listed = text
        .as_deref()
        .map(|bytes| text_inventory(std::str::from_utf8(bytes).map_err(|e| e.to_string())?))
        .transpose()?;
    // Either inventory may authenticate the other. Check these claims against
    // the exact inputs parsed above, never an alternate path or serialization.
    // Studio's public count has always been the number of verified text rows.
    let count = listed.as_ref().map_or(members.len(), BTreeMap::len);
    if let Some(member) = members.remove(TEXT) {
        let bytes = text
            .as_deref()
            .ok_or("claimed PACKAGE_MANIFEST.txt is missing")?;
        member.verify(TEXT, bytes)?;
    }
    if let Some(listed) = &mut listed {
        if let Some(digest) = listed.remove(JSON) {
            if manifest_path.file_name().and_then(|s| s.to_str()) != Some(JSON) {
                return Err(format!("{TEXT} points to a different JSON manifest"));
            }
            digest.verify(JSON, &json)?;
        }
        for (name, member) in &members {
            if listed.remove(*name).as_ref() != Some(&member.digest) {
                return Err(format!("{TEXT} and {JSON} disagree about '{name}'"));
            }
        }
        if let Some(name) = listed.keys().next() {
            return Err(format!("unexpected {TEXT} member '{name}'"));
        }
    }

    check_directory(&dir.join("assets"))?;
    let mut verified = Inventory {
        count,
        files: BTreeMap::new(),
    };
    for (name, member) in members {
        let bytes = required_file(&dir.join(name), Some(member.digest.size))?;
        let actual_sha = member.verify(name, &bytes)?;
        let keep = match purpose {
            PackageUse::Standalone => matches!(name, LEVEL | MESH | IMAGE | AUDIO),
            PackageUse::Portable => name == LAUNCHER_SCRIPT_NAME,
        };
        if keep {
            verified.files.insert(name.to_owned(), (bytes, actual_sha));
        }
    }
    Ok((root, verified))
}

/// Check both inventories of a self-contained Studio export. Return the number
/// of verified text rows and the verified launcher source for Studio's platform
/// and relocation checks. This does not execute the launcher or the player.
pub fn verify_portable_inventory(dir: &Path) -> Result<(usize, String), String> {
    let (_, mut verified) = verify(&dir.join(JSON), PackageUse::Portable)?;
    let (bytes, _) = verified.take(LAUNCHER_SCRIPT_NAME)?;
    let launcher = String::from_utf8(bytes).map_err(|e| format!("{LAUNCHER_SCRIPT_NAME}: {e}"))?;
    Ok((verified.count, launcher))
}

/// Load the packaged level, checked against the scene the manifest describes.
fn take_level(root: &JsonValue, verified: &mut Inventory) -> Result<PlayableLevel, String> {
    let scene = root.get("scene").ok_or("missing scene object")?;
    let expected_level_name = string(scene, "level_name")?;
    let expected_entity_count =
        usize::try_from(number(scene, "entity_count")?).map_err(|e| e.to_string())?;

    let (level_raw, _) = verified.take(LEVEL)?;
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
    Ok(level)
}

/// Check every packaged file, then open the packaged level for play.
pub fn run_manifest_interactive(
    manifest_path: &Path,
    renderer: crate::play::gpu::RendererChoice,
) -> Result<(), String> {
    let (root, mut verified) = verify(manifest_path, PackageUse::Standalone)?;
    let level = take_level(&root, &mut verified)?;
    crate::play::run_interactive_with_level(Some(&level), renderer)
}

pub fn run_manifest_smoke_session(
    manifest_path: &Path,
    frames: usize,
) -> Result<ManifestSmokeReport, String> {
    if frames == 0 {
        return Err("smoke session requires --smoke-frames >= 1".to_string());
    }
    let (root, mut verified) = verify(manifest_path, PackageUse::Standalone)?;
    let level = take_level(&root, &mut verified)?;

    let (glb_bytes, glb_sha256) = verified.take(MESH)?;
    let decoded_glb = import_glb_mesh_bytes(&glb_bytes)?;
    if decoded_glb.positions.is_empty() || decoded_glb.indices.is_empty() {
        return Err("hero_character.glb has empty mesh geometry".to_string());
    }

    let (png_bytes, png_sha256) = verified.take(IMAGE)?;
    let decoded_png = decode_png(&png_bytes, &DecodeLimits::standard_4k())
        .map_err(|e| format!("hero_albedo.png decode failed: {e}"))?;
    if decoded_png.width == 0 || decoded_png.height == 0 || decoded_png.data.is_empty() {
        return Err("hero_albedo.png decoded empty image".to_string());
    }

    let (wav_bytes, wav_sha256) = verified.take(AUDIO)?;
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
