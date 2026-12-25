use asset_db::{AssetKind, sha256_hex};
use game_editor::{HabitProject, SceneEditor, ScriptGraph, ScriptOp};
use game_runtime::{
    play::{GAME_HEIGHT, GAME_WIDTH},
    win32_game::InputState,
};
use live_link::{LiveDocument, level::SculptStamp};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const PLAYER: &str = env!("CARGO_BIN_EXE_habit-player");
const MUSIC: [[i16; 2]; 3] = [[250, -123], [32760, 42], [-30456, 100]];
fn sample() -> (HabitProject, LiveDocument) {
    let mut doc = LiveDocument::new();
    doc.db.upsert(
        "texture://unrelated",
        AssetKind::Texture,
        vec![0; 4],
        BTreeMap::new(),
    );
    let uri = "textures://hero/painted_albedo.png";
    doc.db
        .upsert(uri, AssetKind::Texture, vec![0; 4], BTreeMap::new());
    let hero = doc.db.upsert(
        uri,
        AssetKind::Texture,
        vec![12, 34, 81, 255],
        BTreeMap::from([
            ("width".into(), "1".into()),
            ("height".into(), "1".into()),
            ("format".into(), "rgba8".into()),
        ]),
    );
    let mut scene = SceneEditor::new();
    let start = scene.create_node("Pine", None, [1.5, 0., 13.5], 2.);
    scene.set_instance_override(start, "kind", "spawn").unwrap();
    scene.nodes.get_mut(&start).unwrap().asset_id = Some(hero);
    for z in [4.5, -10.5] {
        let id = scene.create_node(format!("Gem{z}"), None, [1.5, 0., z], 2.);
        scene.set_instance_override(id, "kind", "crystal").unwrap();
    }
    scene.add_sculpt_stamp(SculptStamp {
        center: [1.5, 0., 13.5],
        radius: 6.,
        delta_y: 0.5,
    });
    let mut sprint = ScriptGraph::default();
    let output = sprint.add_node(ScriptOp::Param("collected".into()));
    (
        HabitProject {
            scene,
            name: "Pine Trail".into(),
            sprint,
            output,
        },
        doc,
    )
}
/// A folder of a test's own, gone when the test is over.
struct Scratch(PathBuf);
impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn scratch(label: &str) -> Scratch {
    let p = std::env::temp_dir().join(format!("habit-{label}-{}", std::process::id()));
    fs::create_dir(&p).unwrap();
    Scratch(p)
}
fn invoke(player: &Path, args: &[&Path], success: bool) -> String {
    let output = Command::new(player).args(args).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.success(), success, "{args:?} {stderr}");
    if success {
        String::from_utf8(output.stdout).unwrap()
    } else {
        stderr
    }
}
fn pack(src: &Path, pkg: &Path, success: bool) -> String {
    invoke(Path::new(PLAYER), &[Path::new("pack"), src, pkg], success)
}
fn verify(pkg: &Path, success: bool) -> String {
    invoke(Path::new(PLAYER), &[Path::new("--verify"), pkg], success)
}
fn reseal(dir: &Path) {
    let mut rows = BTreeMap::new();
    for e in fs::read_dir(dir).unwrap() {
        let file = e.unwrap();
        let name = file.file_name().into_string().unwrap();
        if name == "manifest.sha256" {
            continue;
        }
        let raw = fs::read(file.path()).unwrap();
        rows.insert(
            name.clone(),
            format!("{} {} {name}\n", sha256_hex(&raw), raw.len()),
        );
    }
    fs::write(
        dir.join("manifest.sha256"),
        format!("HABIT-BUILD 1\n{}", rows.into_values().collect::<String>()),
    )
    .unwrap();
}

#[test]
fn packaged_game_matches_the_editor_through_completion() {
    let (p, mut doc) = sample();
    let dir = scratch("complete");
    let src = dir.join("source");
    let pkg = dir.join("portable");
    p.write_portable_source(&doc, &MUSIC, "360 W+\n", &src)
        .unwrap();
    assert_eq!(
        fs::read_to_string(src.join("level.habit")).unwrap(),
        p.to_text().unwrap()
    );
    let report = pack(&src, &pkg, true);
    assert_eq!(verify(&pkg, true), report);
    assert!(report.contains("score=2/2 pickups=[38, 87]"));
    let out = dir.join("capture");
    let player = pkg.join(Path::new(PLAYER).file_name().unwrap());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&player).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode & 0o100,
            0o100,
            "packaged player must be owner-executable: {mode:o}"
        );
        assert_eq!(
            mode & 0o022,
            0,
            "packaged player must not be group/world-writable: {mode:o}"
        );
    }
    assert_eq!(
        invoke(&player, &[Path::new("--replay"), &out], true),
        report
    );
    let mut pie = p.start_pie(&mut doc).unwrap();
    let mut frame = vec![0; GAME_WIDTH * GAME_HEIGHT * 4];
    pie.render(&mut doc, &mut frame, GAME_WIDTH, GAME_HEIGHT)
        .unwrap();
    assert!(fs::read(out.join("first.bgra")).unwrap() == frame);
    let mut pcm = Vec::new();
    for tick in 1..=87 {
        pie.step(&InputState {
            forward: true,
            sprint: true,
            ..InputState::default()
        });
        assert_eq!(
            pie.game().score(),
            usize::from(tick >= 38) + usize::from(tick >= 87)
        );
        for (i, sound) in pie
            .game()
            .audio
            .mix_pcm16_block(44100, 735)
            .into_iter()
            .enumerate()
        {
            let sample = i32::from(sound) + i32::from(MUSIC[i / 2 % 3][i % 2]);
            pcm.extend((sample.clamp(-32768, 32767) as i16).to_le_bytes());
        }
    }
    pie.render(&mut doc, &mut frame, GAME_WIDTH, GAME_HEIGHT)
        .unwrap();
    assert!(fs::read(out.join("final.bgra")).unwrap() == frame);
    assert!(fs::read(out.join("mix.s16le")).unwrap() == pcm);
    assert!(pack(&src, &pkg, false).contains("new directory"));
    assert_eq!(verify(&pkg, true), report);
}

#[test]
fn corruption_missing_inputs_or_unfinished_level_cannot_pass() {
    let (p, doc) = sample();
    let dir = scratch("damage");
    let src = dir.join("source");
    let pkg = dir.join("out");
    assert!(
        p.write_portable_source(&LiveDocument::new(), &MUSIC, "360 W+\n", &src)
            .is_err()
    );
    assert!(
        p.write_portable_source(&doc, &[], "360 W+\n", &src)
            .is_err()
    );
    for invalid in ["", "0 W\n", "3601 W\n", "30 ?\n"] {
        assert!(
            p.write_portable_source(&doc, &MUSIC, invalid, &src)
                .is_err()
        );
    }
    assert!(!src.exists());
    let idle = dir.join("idle");
    p.write_portable_source(&doc, &MUSIC, "25 -\n", &idle)
        .unwrap();
    assert!(pack(&idle, &pkg, false).contains("before completion"));
    assert!(!pkg.exists());
    p.write_portable_source(&doc, &MUSIC, "360 W+\n", &src)
        .unwrap();
    pack(&src, &pkg, true);
    let player = Path::new(PLAYER).file_name().unwrap().to_str().unwrap();
    for (name, reason) in [
        ("hero.rgba", "hero revision"),
        ("geometry.mesh", "geometry.mesh"),
        (player, "different player executable"),
    ] {
        let path = pkg.join(name);
        let original = fs::read(&path).unwrap();
        let mut changed = original.clone();
        changed[0] ^= 1;
        fs::write(&path, &changed).unwrap();
        assert!(verify(&pkg, false).contains("manifest mismatch"));
        reseal(&pkg);
        // Only the trusted program in build/ verifies the altered executable.
        assert!(verify(&pkg, false).contains(reason));
        fs::write(&path, &original).unwrap();
        reseal(&pkg);
    }
    assert!(verify(&pkg, true).contains("Pine Trail"));
    let broken = dir.join("broken");
    fs::create_dir(&broken).unwrap();
    assert!(pack(&broken, &dir.join("new"), false).contains("level.habit"));
    assert!(!dir.join("new").exists());
}
