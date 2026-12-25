//! Portable v1 packages must identify the intended files, even when every
//! individual length and checksum is correct.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use desktop_studio::{
    DesktopStudioApp, GAME_EXE_PACKAGE_NAME, LAUNCHER_SCRIPT_NAME, PACKAGED_SDL3,
    PACKAGED_SDL3_LICENSE, verify_portable_game_package,
};
use foundation::json::{JsonValue, parse_json, to_json_compact};

use crate::scratch;
use crate::workspace_bin;

const TEXT: &str = "PACKAGE_MANIFEST.txt";
const JSON: &str = "export_manifest.json";
const LEVEL: &str = "assets/level.bslevel";
const IMAGE: &str = "assets/hero_albedo.png";
const SESSION: &str = "assets/session.bssession";
/// Payload files in a package, with SDL3 and its licence.
const FILES: usize = 9;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn player() -> &'static Path {
    workspace_bin::build("game-runtime", "broadsword-game")
}

fn edit_assets(json: &str, change: impl FnOnce(&mut Vec<JsonValue>)) -> String {
    let mut root = parse_json(json).unwrap();
    let JsonValue::Object(fields) = &mut root else {
        panic!()
    };
    let Some(JsonValue::Array(assets)) = fields.get_mut("assets") else {
        panic!()
    };
    change(assets);
    to_json_compact(&root).unwrap()
}

fn index(assets: &[JsonValue], name: &str) -> usize {
    assets
        .iter()
        .position(|item| item.get("path").unwrap().as_str() == Some(name))
        .unwrap()
}

fn line<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines()
        .find(|line| line.split('|').next() == Some(name))
        .unwrap()
}

fn rejected(dir: &Path, accepted: &mut Vec<String>, case: &str) {
    if verify_portable_game_package(dir).is_ok() {
        accepted.push(case.to_owned());
    }
}

fn check_inventory_references(dir: &Path, text: &str, json: &str) {
    let text_path = dir.join(TEXT);
    let json_path = dir.join(JSON);
    let extra = format!(
        "{JSON}|{}|{:016x}",
        json.len(),
        asset_db::fnv1a_64(json.as_bytes())
    );
    fs::write(&text_path, format!("{text}\n{extra}\n")).unwrap();
    assert_eq!(verify_portable_game_package(dir).unwrap(), FILES + 1);
    let changed = json.replacen(' ', "\t", 1);
    assert_ne!(changed, json);
    assert_eq!(changed.len(), json.len());
    fs::write(&json_path, changed).unwrap();
    assert!(verify_portable_game_package(dir).is_err());

    fs::write(&text_path, text).unwrap();
    let hash = asset_db::sha256_hex(text.as_bytes());
    let fnv = asset_db::fnv1a_64(text.as_bytes());
    let entry = parse_json(&format!(
        r#"{{"path":"{TEXT}","size_bytes":{},"sha256":"{hash}","fnv1a64":"{fnv:016x}"}}"#,
        text.len()
    ))
    .unwrap();
    fs::write(&json_path, edit_assets(json, |assets| assets.push(entry))).unwrap();
    assert_eq!(verify_portable_game_package(dir).unwrap(), FILES);
    let mut lines: Vec<_> = text.lines().collect();
    lines.swap(1, 2);
    let changed = format!("{}\n", lines.join("\n"));
    assert_eq!(changed.len(), text.len());
    fs::write(&text_path, changed).unwrap();
    assert!(verify_portable_game_package(dir).is_err());
    fs::write(text_path, text).unwrap();
    fs::write(json_path, json).unwrap();
}

#[test]
fn inventories_bind_roles_checksums_and_destination_after_relocation() {
    let parent = Scratch(scratch::create_dir(env!("CARGO_TARGET_TMPDIR"), "members"));
    let original = parent.0.join("original");
    DesktopStudioApp::new_cpu_preview()
        .export_portable_game_package(&original, Some(player()))
        .unwrap();
    let moved = parent.0.join("moved game é");
    fs::rename(&original, &moved).unwrap();
    let text_file = moved.join(TEXT);
    let json_file = moved.join(JSON);
    let text = fs::read_to_string(&text_file).unwrap();
    let json = fs::read_to_string(&json_file).unwrap();
    let write = |txt: &str, js: &str| {
        fs::write(&text_file, txt).unwrap();
        fs::write(&json_file, js).unwrap();
    };
    let note = moved.join("my notes.txt");
    fs::copy(moved.join(IMAGE), &note).unwrap();
    let image = fs::read(&note).unwrap();
    assert_eq!(verify_portable_game_package(&moved).unwrap(), FILES);
    let report = game_runtime::manifest::run_manifest_smoke_session(&json_file, 2).unwrap();
    assert_eq!(report.png_sha256, asset_db::sha256_hex(&image));
    assert!(report.dist_moved > 0.0);
    check_inventory_references(&moved, &text, &json);
    let mut accepted = Vec::new();
    let duplicate = text.replace(line(&text, LEVEL), line(&text, IMAGE));
    write(&duplicate, &json);
    rejected(&moved, &mut accepted, "text duplicate replaces level");
    let duplicate = edit_assets(&json, |assets| {
        let level = index(assets, LEVEL);
        assets[level] = assets[index(assets, IMAGE)].clone();
    });
    write(&text, &duplicate);
    rejected(&moved, &mut accepted, "JSON duplicate replaces level");

    for missing in [LEVEL, GAME_EXE_PACKAGE_NAME, LAUNCHER_SCRIPT_NAME, SESSION] {
        let shorter = text.replace(line(&text, missing), "");
        let fewer = edit_assets(&json, |items| {
            items.remove(index(items, missing));
        });
        write(&shorter, &json);
        rejected(&moved, &mut accepted, &format!("only JSON lists {missing}"));
        write(&text, &fewer);
        rejected(&moved, &mut accepted, &format!("only text lists {missing}"));
        write(&shorter, &fewer);
        if missing == SESSION {
            let session = moved.join(SESSION);
            let saved = parent.0.join("saved.bssession");
            fs::rename(&session, &saved).unwrap();
            assert_eq!(verify_portable_game_package(&moved).unwrap(), FILES - 1);
            fs::rename(saved, session).unwrap();
        } else {
            rejected(&moved, &mut accepted, &format!("neither lists {missing}"));
        }
    }

    for (field, wrong) in [
        ("kind", JsonValue::String("texture".to_owned())),
        ("size_bytes", JsonValue::Int(-1)),
        ("sha256", JsonValue::String("0".repeat(64))),
        ("fnv1a64", JsonValue::String("0".repeat(16))),
    ] {
        let changed = edit_assets(&json, |assets| {
            let level = index(assets, LEVEL);
            let JsonValue::Object(fields) = &mut assets[level] else {
                panic!()
            };
            assert_ne!(fields.insert(field.to_owned(), wrong.clone()), Some(wrong));
        });
        write(&text, &changed);
        rejected(&moved, &mut accepted, &format!("wrong level {field}"));
    }
    let mut altered = parse_json(&json).unwrap();
    let JsonValue::Object(root) = &mut altered else {
        panic!()
    };
    let Some(JsonValue::Object(exe)) = root.get_mut("executable") else {
        panic!()
    };
    exe.insert("size_bytes".into(), JsonValue::Int(1));
    write(&text, &to_json_compact(&altered).unwrap());
    rejected(&moved, &mut accepted, "conflicting executable length");
    let shadow = json.replacen('{', r#"{"\u0061ssets":[],"#, 1);
    write(&text, &shadow);
    rejected(&moved, &mut accepted, "shadowed assets key");
    let bad_length = format!(
        "{IMAGE}|{}|{:016x}",
        image.len() + 1,
        asset_db::fnv1a_64(&image)
    );
    write(&text.replace(line(&text, IMAGE), &bad_length), &json);
    rejected(&moved, &mut accepted, "wrong text length");

    // All of these additions exist, with the very same bytes and valid hashes
    // in *both* lists. A successful open or checksum is insufficient.
    for extra in [
        "my notes.txt",
        "assets/HERO_ALBEDO.png",
        "assets/hero_albedo.ｐｎｇ",
        "assets/./hero_albedo.png",
    ] {
        if !moved.join(extra).exists() {
            fs::copy(&note, moved.join(extra)).unwrap();
        }
        let extra_line = line(&text, IMAGE).replace(IMAGE, extra);
        let additional = edit_assets(&json, |items| {
            let mut item = items[index(items, IMAGE)].clone();
            let JsonValue::Object(fields) = &mut item else {
                panic!()
            };
            fields.insert("path".into(), JsonValue::String(extra.into()));
            items.push(item);
        });
        write(&format!("{text}\n{extra_line}\n"), &additional);
        rejected(&moved, &mut accepted, extra);
    }
    write(&text, &json);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        for member in [
            JSON,
            TEXT,
            "assets",
            LEVEL,
            LAUNCHER_SCRIPT_NAME,
            GAME_EXE_PACKAGE_NAME,
        ] {
            let target = moved.join(member);
            let other = parent.0.join("original-file");
            fs::rename(&target, &other).unwrap();
            symlink(&other, &target).unwrap();
            rejected(&moved, &mut accepted, &format!("symlinked {member}"));
            fs::remove_file(&target).unwrap();
            fs::rename(other, target).unwrap();
        }
        let alias = parent.0.join("linked");
        symlink(&moved, &alias).unwrap();
        rejected(&alias, &mut accepted, "linked package root");
    }
    write(&text, &edit_assets(&json, |assets| assets.reverse()));
    assert_eq!(verify_portable_game_package(&moved).unwrap(), FILES);
    assert_eq!(fs::read(&note).unwrap(), image);
    assert!(accepted.is_empty(), "accepted {accepted:?}");
}

/// SDL3 travels with its licence. An update made without SDL3 must not leave
/// the old library behind for the launcher to load unverified.
#[test]
fn sdl3_and_its_licence_are_added_checked_and_removed_together() {
    let parent = Scratch(scratch::create_dir(env!("CARGO_TARGET_TMPDIR"), "sdl3"));
    let out = parent.0.join("game");
    let empty = parent.0.join("no sdl3 here");
    fs::create_dir(&empty).unwrap();
    // The player must sit beside Studio, which the CLI packages.
    player();
    let export = |sdl3: Option<&Path>| {
        let mut studio = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"));
        studio
            .current_dir(&parent.0)
            .arg("--package-game")
            .arg(&out);
        if let Some(dir) = sdl3 {
            studio.env("FORGE_SDL3_DIR", dir);
        }
        let output = studio.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let pair = [PACKAGED_SDL3, PACKAGED_SDL3_LICENSE];
    assert!(!export(None).contains("SDL3 not included"));
    assert_eq!(verify_portable_game_package(&out).unwrap(), FILES);
    let library = audio_device::backend::sdl3_library_file().unwrap();
    assert_eq!(
        fs::read(out.join(PACKAGED_SDL3)).unwrap(),
        fs::read(&library).unwrap()
    );
    let licence = fs::read_to_string(out.join(PACKAGED_SDL3_LICENSE)).unwrap();
    assert!(licence.contains("Sam Lantinga"), "{licence}");
    let launcher = fs::read_to_string(out.join(LAUNCHER_SCRIPT_NAME)).unwrap();
    // On Windows the game looks beside itself.
    assert_eq!(launcher.contains("FORGE_SDL3_DIR"), cfg!(unix), "{launcher}");

    let mut accepted = Vec::new();
    let text = fs::read_to_string(out.join(TEXT)).unwrap();
    let json = fs::read_to_string(out.join(JSON)).unwrap();
    for name in pair {
        fs::write(out.join(TEXT), text.replace(line(&text, name), "")).unwrap();
        let fewer = edit_assets(&json, |items| {
            items.remove(index(items, name));
        });
        fs::write(out.join(JSON), fewer).unwrap();
        rejected(&out, &mut accepted, &format!("package without {name}"));
        fs::write(out.join(TEXT), &text).unwrap();
        fs::write(out.join(JSON), &json).unwrap();
        let bytes = fs::read(out.join(name)).unwrap();
        let mut changed = bytes.clone();
        changed[0] ^= 1;
        fs::write(out.join(name), changed).unwrap();
        rejected(&out, &mut accepted, &format!("altered {name}"));
        fs::write(out.join(name), bytes).unwrap();
    }
    assert!(accepted.is_empty(), "accepted {accepted:?}");

    let summary = export(Some(&empty));
    assert!(summary.contains("SDL3 not included"), "{summary}");
    assert_eq!(verify_portable_game_package(&out).unwrap(), FILES - 2);
    for name in pair {
        assert!(!out.join(name).exists(), "{name} was left behind");
    }
    let launcher = fs::read_to_string(out.join(LAUNCHER_SCRIPT_NAME)).unwrap();
    assert!(!launcher.contains("FORGE_SDL3_DIR"), "{launcher}");

    export(None);
    assert_eq!(verify_portable_game_package(&out).unwrap(), FILES);
}
