//! The `breakable` line of the level format: round trips, copies of prefabs and clear errors.

use std::collections::BTreeSet;

use live_link::level_document::*;

const ASSETS: &str = "
asset wall model \"wall.glb\"
  bytes 1
  sha256 0000000000000000000000000000000000000000000000000000000000000000

asset rock texture \"rock.png\"
  bytes 1
  sha256 0000000000000000000000000000000000000000000000000000000000000001

asset puff effect \"puff.bsfx\"
  bytes 1
  sha256 0000000000000000000000000000000000000000000000000000000000000002

asset crack sound \"crack.wav\"
  bytes 1
  sha256 0000000000000000000000000000000000000000000000000000000000000003
";

fn read(body: &str) -> Result<LevelDocument, String> {
    let text = format!(
        "BSLEVEL 2\n\nlevel \"Ruin\"\n\nworld\n  size 40 12 40\n  gravity 0 -9.81 0\n{ASSETS}\n{body}"
    );
    LevelDocument::from_text(&text).map_err(|error| error.to_string())
}

fn wall(lines: &str) -> String {
    format!("entity 1 \"wall\"\n  model wall\n  collider box 4 2 0.3 static\n  {lines}\n")
}

fn breaking(level: &LevelDocument, id: u64) -> Option<Breakable> {
    let all = level.resolve().unwrap();
    let entity = all.into_iter().find(|entity| entity.id == id).unwrap();
    entity.components.breakable.clone()
}

#[test]
fn every_way_to_break_is_kept() {
    let full = "breakable chunks 40 again 4 strength 700 density 2300 bears 200000 held bottom \
                seed 3 inside rock color 0.5 0.4 0.3 dust puff sound crack";
    let level = read(&wall(full)).unwrap();
    assert_eq!(
        breaking(&level, 1).unwrap(),
        Breakable {
            pattern: BreakPattern::Chunks(40),
            again: 4,
            strength: 700.0,
            density: 2300.0,
            bears: Some(200_000.0),
            held: Held::Bottom,
            seed: 3,
            inside: Some("rock".into()),
            inside_color: [0.5, 0.4, 0.3],
            dust: Some("puff".into()),
            sound: Some("crack".into()),
        }
    );
    let text = level.to_text().unwrap();
    assert!(text.contains(full), "{text}");
    let used = BTreeSet::from(["wall", "rock", "puff", "crack"]);
    assert_eq!(level.used_assets(), used);

    for (line, pattern) in [
        ("shards 60 held edges", BreakPattern::Shards(60)),
        (
            "planks 0.2 1.5 held top",
            BreakPattern::Planks {
                width: 0.2,
                length: 1.5,
            },
        ),
        (
            "bricks 0.25 0.07 0.12 held bottom",
            BreakPattern::Bricks([0.25, 0.07, 0.12]),
        ),
    ] {
        let level = read(&wall(&format!("breakable {line}"))).unwrap();
        let found = breaking(&level, 1).unwrap();
        assert_eq!(found.pattern, pattern);
        assert_eq!(found.strength, Breakable::DEFAULT_STRENGTH);
        let text = level.to_text().unwrap();
        assert_eq!(LevelDocument::from_text(&text).unwrap(), level, "{text}");
    }
}

#[test]
fn a_copy_changes_how_it_breaks() {
    let prefab = "prefab crate\n  node 1 \"crate\"\n    model wall\n    collider box 1 1 1 dynamic 20\n    \
                  breakable chunks 12\n\n";
    let body = format!(
        "{prefab}entity 1 \"a\"\n  copy-of crate\n\nentity 2 \"b\"\n  copy-of crate\n  \
         override 1 breakable chunks 30\n\nentity 3 \"c\"\n  copy-of crate\n  \
         override 1 without breakable\n"
    );
    let level = read(&body).unwrap();
    let pieces = |id| breaking(&level, id).map(|b| b.pattern);
    assert_eq!(pieces(1), Some(BreakPattern::Chunks(12)));
    assert_eq!(pieces(2), Some(BreakPattern::Chunks(30)));
    assert_eq!(pieces(3), None);
    let text = level.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&text).unwrap(), level);

    // What a copy changes has to fit the rest of it.
    let frozen = format!(
        "{prefab}entity 1 \"a\"\n  copy-of crate\n  override 1 collider box 1 1 1 static\n"
    );
    let error = read(&frozen).unwrap_err();
    assert!(error.contains("has to be held"), "{error}");
}

#[test]
fn wrong_lines_say_what_is_wrong() {
    let entity = |lines: &str| format!("entity 1 \"x\"\n{lines}\n");
    let cases = [
        (wall("breakable chunks 40"), "has to be held"),
        (wall("breakable chunks 1 held bottom"), "2 pieces or more"),
        (wall("breakable chunks 40 again 0 held top"), "1 to 64"),
        (
            wall("breakable chunks 4000 again 9 held top"),
            "more than 5000",
        ),
        (wall("breakable bricks 1 0 1 held bottom"), "brick size"),
        (wall("breakable chunks 9 strength 0 held top"), "strength"),
        (wall("breakable dust 9"), "not a way to break"),
        (wall("breakable chunks 9 held left"), "not a way to be held"),
        (
            wall("breakable chunks 9 held top inside puff"),
            "needs a texture",
        ),
        (
            wall("breakable chunks 9 held top dust rock"),
            "needs a effect",
        ),
        (wall("breakable chunks 9 held top sound bang"), "not listed"),
        (
            entity("  collider box 1 1 1 static\n  breakable chunks 9 held top"),
            "needs a model",
        ),
        (
            entity("  model wall\n  breakable chunks 9"),
            "static or dynamic collider",
        ),
        (
            entity("  model wall\n  collider box 1 1 1 kinematic\n  breakable chunks 9"),
            "static or dynamic collider",
        ),
        (
            entity("  model wall\n  collider box 1 1 1 dynamic 9\n  breakable chunks 9 held top"),
            "has to be loose",
        ),
    ];
    for (body, wanted) in cases {
        let error = read(&body).unwrap_err();
        assert!(error.contains(wanted), "{body}\n{error}");
    }
}
