//! Exports the example game and plays the package with the real program.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use game_runtime::world::{
    Game, GameOptions, PACKAGE_MANIFEST, Package, Player, Project, Show, Source, export,
    is_package, smoke,
};
use gpu::scene::{Quality, SceneCapture};
use live_link::level_document::{Asset, AssetKind};
use mediaio::png::export_rgba_png_bytes;

use crate::support::{Folder, copy_folder, key_and_door};

const PROGRAM: &str = env!("CARGO_BIN_EXE_broadsword-game");

fn files(folder: &Path, inside: &str, out: &mut BTreeSet<String>) {
    for entry in fs::read_dir(folder.join(inside)).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let path = if inside.is_empty() {
            name
        } else {
            format!("{inside}/{name}")
        };
        if entry.file_type().unwrap().is_dir() {
            files(folder, &path, out);
        } else {
            out.insert(path);
        }
    }
}

fn player() -> Player {
    Player {
        program: PathBuf::from(PROGRAM),
        sdl3: None,
        pictures: false,
    }
}

#[test]
fn a_package_has_exactly_the_listed_files_and_runs_elsewhere() {
    let folder = Folder::new("package");
    let source = folder.0.join("source");
    copy_folder(&key_and_door(), &source);
    let settings = source.join("levels/network.toml");
    fs::write(settings, "max_players = 4\nkilobytes_per_second = 12.5\n").unwrap();
    let project = Project::open(&source.join("levels/gate.bslevel")).unwrap();
    let target = folder.0.join("out/game");
    let package = export(&project, &target, "key_and_door", &player()).unwrap();

    let mut found = BTreeSet::new();
    files(&target, "", &mut found);
    assert!(found.remove(PACKAGE_MANIFEST));
    let listed: BTreeSet<String> = package.paths().map(str::to_owned).collect();
    assert_eq!(found, listed);
    // Besides the assets of the levels there is only this. The model maker stays at home.
    let mut others = listed;
    for asset in project.asset_paths().unwrap() {
        assert!(others.remove(&asset), "{asset} is missing");
    }
    let program = Path::new(PROGRAM).file_name().unwrap().to_str().unwrap();
    others
        .retain(|path| path != program && !path.starts_with("launch") && !path.starts_with("run"));
    let rest = [
        "THIRD_PARTY_NOTICES.md",
        "levels/gate.bslevel",
        "levels/input.toml",
        "levels/network.toml",
        "levels/vault.bslevel",
        "words/de.bswords",
        "words/en.bswords",
    ];
    assert_eq!(others.into_iter().collect::<Vec<_>>(), rest);
    assert_eq!(package.project().unwrap().network, project.network);
    assert_eq!(project.network.bytes_per_second, 12_800);

    // Neither the project nor the first place of the package is needed.
    let moved = folder.0.join("another place");
    fs::rename(&target, &moved).unwrap();
    fs::remove_dir_all(&source).unwrap();
    let manifest = moved.join(PACKAGE_MANIFEST);
    assert!(is_package(&manifest));
    Package::open(&manifest).unwrap().verify().unwrap();
    let here = smoke(Source::Package(&manifest), 60).unwrap();
    assert_eq!((here.level.as_str(), here.sounds), ("gate", 0));
    let run = |extra: &[&str]| {
        Command::new(moved.join(program))
            .current_dir(&folder.0)
            .arg("--manifest")
            .arg(&manifest)
            .args(extra)
            .output()
            .unwrap()
    };
    let out = run(&["--play", "--smoke-frames", "60"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains(&format!("checksum={:016x}", here.checksum)),
        "{text}"
    );

    fs::write(moved.join("sounds/alarm.wav"), b"RIFF").unwrap();
    let out = run(&[]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && error.contains("sounds/alarm.wav"),
        "{error}"
    );
}

/// Brings every level to the graphics card and says whether pictures are left to be compressed.
fn compresses(project: &Project, pictures: u32) -> bool {
    let mut some = false;
    for name in project.levels.keys() {
        let mut capture = SceneCapture::new().unwrap();
        let level = project.folder.join(format!("{name}.bslevel"));
        let project = Project::open(&level).unwrap();
        let mut game = Game::new(project, GameOptions::default()).unwrap();
        game.set_quality(Quality {
            pictures,
            ..Quality::HIGH
        });
        let mut show = Show::default();
        show.sync(&game, capture.renderer_mut()).unwrap();
        assert_eq!(show.take_notes(), [""; 0], "{name}");
        some |= capture.renderer().is_compressing();
    }
    some
}

#[test]
fn a_package_brings_its_pictures_as_graphics_cards_keep_them() {
    let folder = Folder::new("pictures");
    let source = folder.0.join("source");
    copy_folder(&key_and_door(), &source);
    let project = Project::open(&source.join("levels/gate.bslevel")).unwrap();
    let player = Player {
        pictures: true,
        ..player()
    };
    let target = folder.0.join("game");
    let package = export(&project, &target, "key_and_door", &player).unwrap();
    let packed = package.paths().filter(|path| path.starts_with("packed/"));
    if let Some(why) = &package.lacks_pictures {
        eprintln!("without pictures: {why}");
        assert_eq!(packed.count(), 0);
        return;
    }
    assert!(packed.count() > 10);
    package.verify().unwrap();
    let inside = package.project().unwrap();
    for most in [u32::MAX, 1024, 256] {
        assert!(!compresses(&inside, most), "{most}");
    }
    assert!(!target.join(".broadsword").exists());
    fs::remove_dir_all(target.join("packed")).unwrap();
    assert!(compresses(&inside, u32::MAX), "nothing would be missed");
}

/// What the next start would make of the sky and of decal pictures comes with the game.
#[test]
fn a_package_brings_what_is_made_of_its_sky_and_decal_pictures() {
    let folder = Folder::new("sky-and-decals");
    let source = folder.0.join("source");
    let yard = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/skid_yard");
    copy_folder(&yard, &source);
    let texels = (0..256 * 128).flat_map(|i| [(i % 256) as u8, (i / 256) as u8, 200, 255]);
    let sky = export_rgba_png_bytes(256, 128, &texels.collect::<Vec<u8>>()).unwrap();
    fs::write(source.join("sky.png"), sky).unwrap();
    let sky = Asset::from_file(&source, AssetKind::Texture, "sky.png").unwrap();
    let level = source.join("levels/yard.bslevel");
    let text = fs::read_to_string(&level).unwrap();
    let asset = format!(
        "asset sky texture \"sky.png\"\n  sha256 {}\n  bytes {}\n\nasset arrow decal",
        sky.sha256, sky.bytes
    );
    let text = text.replacen("asset arrow decal", &asset, 1);
    let text = text.replacen("world\n", "world\n  sky-texture sky\n", 1);
    fs::write(&level, text).unwrap();

    let project = Project::open(&level).unwrap();
    let player = Player {
        pictures: true,
        ..player()
    };
    let target = folder.0.join("game");
    let package = export(&project, &target, "skid_yard", &player).unwrap();
    if let Some(why) = &package.lacks_pictures {
        eprintln!("without pictures: {why}");
        return;
    }
    let brought = || {
        let made = package.paths().filter(|path| path.ends_with(".made"));
        let lengths = made.map(|path| fs::metadata(target.join(path)).unwrap().len());
        lengths.collect::<Vec<u64>>()
    };
    // The blurred cubes of a sky 256 pixels wide, with the size of its picture and a sum, and
    // the relief and roughness of a decal at 512 texels down to 4, with a sum.
    let sky = 8
        + (1..7)
            .map(|level| (128_u64 >> level).pow(2) * 48)
            .sum::<u64>()
        + 32 * 32 * 48
        + 8;
    let details = (0..8)
        .map(|level| (512_u64 >> level).pow(2) * 4)
        .sum::<u64>()
        + 8;
    let brought = brought();
    assert!(brought.contains(&sky), "{sky} {brought:?}");
    assert!(brought.contains(&details), "{details} {brought:?}");
    package.verify().unwrap();
    let inside = package.project().unwrap();
    compresses(&inside, u32::MAX);
    assert!(!target.join(".broadsword").exists());
}

#[test]
fn a_failed_export_leaves_nothing_behind() {
    let folder = Folder::new("failed");
    let source = folder.0.join("source");
    copy_folder(&key_and_door(), &source);
    let project = Project::open(&source.join("levels/gate.bslevel")).unwrap();
    let out = folder.0.join("out");
    let nobody = Player {
        program: source.join("no such program"),
        sdl3: None,
        pictures: false,
    };
    let error = export(&project, &out.join("game"), "game", &nobody).unwrap_err();
    assert!(error.contains("no such program"), "{error}");
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);

    // It does not write over anything either.
    fs::create_dir(out.join("game")).unwrap();
    let error = export(&project, &out.join("game"), "game", &player()).unwrap_err();
    assert!(error.contains("already there"), "{error}");
}

#[test]
fn the_program_plays_version_two_levels() {
    let level = key_and_door().join("levels/gate.bslevel");
    let run = |arguments: &[&str]| {
        let out = Command::new(PROGRAM)
            .arg("--level")
            .arg(&level)
            .args(arguments)
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (out.status.success(), text(&out.stdout), text(&out.stderr))
    };
    let (ok, text, error) = run(&["--smoke-frames", "90"]);
    assert!(ok, "{error}");
    for part in [
        "ok level=gate",
        "frames=90",
        "entities=16",
        "outcome=playing",
    ] {
        assert!(text.contains(part), "`{part}` is not in {text}");
    }
    let (ok, _, error) = run(&["--smoke-frames", "9", "--renderer", "cpu"]);
    assert!(!ok && error.contains("version 2"), "{error}");
}
