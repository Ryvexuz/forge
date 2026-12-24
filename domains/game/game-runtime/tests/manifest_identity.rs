//! Exercise the standalone loader without Studio or its package writer.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use asset_db::{fnv1a_64, sha256_hex};
use game_runtime::manifest::{ManifestSmokeReport, run_manifest_smoke_session};
use live_link::{export_glb_bytes, level::PlayableLevel};

const LEVEL: &str = "assets/level.bslevel";
const MESH: &str = "assets/hero_character.glb";
const IMAGE: &str = "assets/hero_albedo.png";
const AUDIO: &str = "assets/soundtrack.wav";
const TEXT: &str = "PACKAGE_MANIFEST.txt";
const JSON: &str = "export_manifest.json";

struct Game(PathBuf);

impl Game {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fs::create_dir_all(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "manifest-{}-{}-é",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let game = Self(dir);
        fs::create_dir(game.0.join("assets")).unwrap();
        let level = PlayableLevel::new("courtyard").to_text().unwrap();
        let triangle = export_glb_bytes(
            "triangle",
            &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            &[[0., 0., 1.]; 3],
            &[[0.5, 0.4, 0.3]; 3],
            &[[0, 1, 2]],
        )
        .unwrap();
        let image = mediaio::png::export_rgba_png_bytes(1, 1, &[17, 42, 65, 255]).unwrap();
        let silence = mediaio::wav::encode_pcm16_wav_bytes(48_000, &[0; 8]);
        fs::write(game.0.join(LEVEL), level).unwrap();
        fs::write(game.0.join(MESH), triangle).unwrap();
        fs::write(game.0.join(IMAGE), image).unwrap();
        fs::write(game.0.join(AUDIO), silence).unwrap();
        game
    }

    fn entry(&self, name: &str) -> String {
        let bytes = fs::read(self.0.join(name)).unwrap();
        format!(
            r#"{{"path":"{name}","size_bytes":{},"sha256":"{}","fnv1a64":"{:016x}"}}"#,
            bytes.len(),
            sha256_hex(&bytes),
            fnv1a_64(&bytes)
        )
    }

    // A v1 standalone player can be distributed separately. These four assets
    // carry their own integrity fields, with no session, launcher or kind tag.
    fn json(&self) -> String {
        let assets = [LEVEL, MESH, IMAGE, AUDIO].map(|name| self.entry(name));
        format!(
            r#"{{
                "schema_version":1,"is_authored_scene":true,"is_demo_fallback":false,
                "executable":{{"present":true,"package_path":"broadsword-game"}},
                "scene":{{"level_name":"courtyard","entity_count":0}},
                "assets":[{}]
            }}"#,
            assets.join(",")
        )
    }

    fn text(&self, names: &[&str]) -> String {
        let mut text = String::from("BSGAMEPKG 1\r\n");
        for name in names {
            let bytes = fs::read(self.0.join(name)).unwrap();
            text.push_str(&format!(
                "{name}|{}|{:016x}\r\n",
                bytes.len(),
                fnv1a_64(&bytes)
            ));
        }
        text
    }

    fn load(&self, json: &str) -> Result<ManifestSmokeReport, String> {
        let file = self.0.join(JSON);
        fs::write(&file, json).unwrap();
        run_manifest_smoke_session(&file, 2)
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn standalone_json_only_and_text_in_different_order_load_the_same_real_assets() {
    let game = Game::new();
    let json = game.json();
    let json_only = game.load(&json).unwrap();
    assert_eq!(json_only.level_name, "courtyard");
    assert_eq!(json_only.glb_name, "triangle");
    assert_eq!((json_only.glb_verts, json_only.glb_tris), (3, 1));
    assert_eq!((json_only.png_width, json_only.png_height), (1, 1));
    assert_eq!(
        (json_only.wav_sample_rate, json_only.wav_frames),
        (48_000, 8)
    );
    assert!(json_only.dist_moved > 0.0);
    fs::write(game.0.join(TEXT), game.text(&[AUDIO, MESH, LEVEL, IMAGE])).unwrap();
    let with_text = game
        .load(&json.replace("broadsword-game", "broadsword-game.exe"))
        .unwrap();
    assert_eq!(with_text.glb_sha256, json_only.glb_sha256);
    assert_eq!(with_text.png_sha256, json_only.png_sha256);
    assert_eq!(with_text.wav_sha256, json_only.wav_sha256);
    assert_eq!(with_text.frames, 2);
}

#[test]
fn one_inventory_can_attest_to_the_other_without_counting_it_as_a_payload() {
    let game = Game::new();
    let json = game.json();
    let file = game.0.join(TEXT);
    fs::write(game.0.join(JSON), &json).unwrap();
    let with_json = game.text(&[AUDIO, LEVEL, MESH, IMAGE, JSON]);
    fs::write(&file, with_json).unwrap();
    game.load(&json).unwrap();
    let changed = json.replacen(' ', "\t", 1);
    assert_ne!(changed, json);
    assert_eq!(changed.len(), json.len());
    assert!(game.load(&changed).is_err());

    let text = game.text(&[AUDIO, LEVEL, MESH, IMAGE]);
    fs::write(&file, &text).unwrap();
    let assets = format!(r#""assets":[{},"#, game.entry(TEXT));
    let with_text = json.replace(r#""assets":["#, &assets);
    assert_ne!(with_text, json);
    game.load(&with_text).unwrap();
    let reordered = game.text(&[AUDIO, LEVEL, IMAGE, MESH]);
    assert_ne!(reordered, text);
    assert_eq!(reordered.len(), text.len());
    fs::write(file, reordered).unwrap();
    assert!(game.load(&with_text).is_err());
}

#[test]
fn a_present_text_inventory_must_identify_each_shared_member_once() {
    let game = Game::new();
    let json = game.json();
    let path = game.0.join(TEXT);
    let mut accepted = Vec::new();
    for (label, names) in [
        ("empty", vec![]),
        ("missing image", vec![LEVEL, MESH, AUDIO]),
        (
            "duplicate in place of mesh",
            vec![LEVEL, LEVEL, IMAGE, AUDIO],
        ),
        ("extra duplicate", vec![LEVEL, MESH, IMAGE, AUDIO, AUDIO]),
    ] {
        fs::write(&path, game.text(&names)).unwrap();
        if game.load(&json).is_ok() {
            accepted.push(label);
        }
    }
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    if game.load(&json).is_ok() {
        accepted.push("directory treated as absent inventory");
    }
    assert!(accepted.is_empty(), "accepted {accepted:?}");
}

#[test]
fn valid_hashes_do_not_authorize_aliases_duplicates_or_foreign_assets() {
    let game = Game::new();
    let json = game.json();
    let level = game.entry(LEVEL);
    let mut accepted = Vec::new();
    for extra in [
        LEVEL,
        "assets/ℓevel.bslevel",
        "assets/LEVEL.bslevel",
        "private.txt",
    ] {
        if !game.0.join(extra).exists() {
            fs::copy(game.0.join(LEVEL), game.0.join(extra)).unwrap();
        }
        let altered = json.replace(&level, &format!("{level},{}", game.entry(extra)));
        if game.load(&altered).is_ok() {
            accepted.push(extra);
        }
    }
    for (label, altered) in [
        (
            "duplicate role key",
            json.replace(
                r#""path":"assets/level"#,
                r#""\u0070ath":"private.txt","path":"assets/level"#,
            ),
        ),
        (
            "duplicate assets key",
            json.replace(r#""assets":["#, r#""assets":[],"assets":["#),
        ),
        (
            "mislabeled role",
            json.replace(
                r#""path":"assets/level"#,
                r#""kind":"texture","path":"assets/level"#,
            ),
        ),
    ] {
        assert_ne!(altered, json);
        if game.load(&altered).is_ok() {
            accepted.push(label);
        }
    }
    assert!(accepted.is_empty(), "accepted {accepted:?}");
}

#[cfg(unix)]
#[test]
fn links_cannot_substitute_for_verified_payloads_or_hide_the_optional_inventory() {
    use std::os::unix::fs::symlink;

    let game = Game::new();
    let json = game.json();
    let mut accepted = Vec::new();
    let text = game.0.join(TEXT);
    symlink("missing", &text).unwrap();
    if game.load(&json).is_ok() {
        accepted.push("dangling text manifest");
    }
    fs::remove_file(text).unwrap();
    let source = game.0.join("source");
    let image = game.0.join(IMAGE);
    fs::rename(&image, &source).unwrap();
    symlink(&source, &image).unwrap();
    if game.load(&json).is_ok() {
        accepted.push("symlinked image");
    }
    fs::remove_file(&image).unwrap();
    fs::hard_link(&source, &image).unwrap();
    if game.load(&json).is_ok() {
        accepted.push("hard-linked image");
    }
    fs::remove_file(&image).unwrap();
    fs::rename(&source, &image).unwrap();
    let assets = game.0.join("assets");
    fs::rename(&assets, &source).unwrap();
    symlink(&source, &assets).unwrap();
    if game.load(&json).is_ok() {
        accepted.push("symlinked assets directory");
    }
    assert!(accepted.is_empty(), "accepted {accepted:?}");
}
