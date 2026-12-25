//! The lines that give an entity a cutscene: round trips, prefabs and clear errors.

use live_link::level_document::*;

fn read(body: &str) -> Result<LevelDocument, String> {
    let asset = format!(
        "asset arrival sequence \"cuts/arrival.bsseq\"\n  sha256 {}\n  bytes 10\n",
        "0".repeat(64)
    );
    let text = format!("BSLEVEL 2\n\nlevel \"Scenes\"\n\n{asset}\n{body}");
    let level = LevelDocument::from_text(&text).map_err(|error| error.to_string())?;
    level.validate().map_err(|error| error.to_string())?;
    Ok(level)
}

const SCENE: &str = "prefab gate
  node 1 \"Gate\"
    sequence arrival
    role \"Bar\" 2
  node 2 \"Bar\"
    parent 1

entity 1 \"Arrival\"
  sequence arrival speed 0.5 start
  role \"Gate keeper\" 2
  role \"Guard\" 1

entity 2 \"Guard\"

entity 3 \"North gate\"
  copy-of gate

entity 4 \"South gate\"
  copy-of gate
  override 1 sequence arrival start
  override 1 role \"Bar\" 2
";

#[test]
fn a_cutscene_and_its_roles_round_trip() {
    let level = read(SCENE).unwrap();
    let saved = level.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&saved).unwrap(), level, "{saved}");
    for line in SCENE.lines().filter(|line| !line.is_empty()) {
        assert!(saved.lines().any(|kept| kept == line), "{line}\n{saved}");
    }
    assert!(level.used_assets().contains("arrival"));

    let all = level.resolve().unwrap();
    let scene = |id: u64| {
        let entity = all.iter().find(|entity| entity.id == id).unwrap();
        entity.components.sequence.clone().unwrap()
    };
    assert_eq!((scene(1).start, scene(1).speed), (true, 0.5));
    assert_eq!(scene(1).roles["Gate keeper"], 2);
    // The role inside a prefab goes to the part of the same copy.
    let bar = all.iter().find(|e| e.parent == Some(3)).unwrap().id;
    assert_eq!((scene(3).roles["Bar"], scene(3).start), (bar, false));
    assert_eq!((scene(4).roles["Bar"], scene(4).start), (2, true));
}

#[test]
fn what_is_wrong_is_said() {
    for (body, message) in [
        (
            "entity 1 \"A\"\n  role \"Guard\" 1\n",
            "`role` needs a `sequence` line",
        ),
        (
            "entity 1 \"A\"\n  sequence arrival\n  role \"Guard\" 9\n",
            "gives the role \"Guard\" to entity 9, which does not exist",
        ),
        (
            "entity 1 \"A\"\n  sequence arrival\n  role \"B\" 1\n  role \"B\" 1\n",
            "the role \"B\" is given twice",
        ),
        ("entity 1 \"A\"\n  sequence arrival speed -1\n", "speed"),
        ("entity 1 \"A\"\n  sequence other\n", "other"),
    ] {
        let error = read(body).unwrap_err();
        assert!(error.contains(message), "{error}");
    }
}
