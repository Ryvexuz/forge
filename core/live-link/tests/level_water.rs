//! The lines of water: round trips and clear errors.

use live_link::level_document::*;

fn read(body: &str) -> Result<LevelDocument, String> {
    let text = format!("BSLEVEL 2\n\nlevel \"Coast\"\n\n{body}");
    let level = LevelDocument::from_text(&text).map_err(|error| error.to_string())?;
    level.validate().map_err(|error| error.to_string())?;
    Ok(level)
}

const COAST: &str = "prefab pool
  node 1 \"Pool\"
    water lake 4 8

entity 1 \"Sea\"
  water sea deep 40 flow 0.5 -1 waves 1.2 30 to -60 color 0 0.1 0.2 clear 12 foam 0

entity 2 \"Lake\"
  water lake 40 25.5 deep 5 waves 0.1 3

entity 3 \"Brook\"
  path width 7
  point 0 9 0
  point 0 8 -30
  water river bed 6 deep 1.5 flow -1.6 foam 1

entity 4 \"Falls\"
  path width 4
  point 0 9 0
  point 0 1 -3
  water river

entity 5 \"Copy\"
  copy-of pool
  override 1 water lake 6 6 clear 1
";

#[test]
fn water_round_trips() {
    let level = read(COAST).unwrap();
    let saved = level.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&saved).unwrap(), level, "{saved}");
    for line in COAST.lines().filter(|line| !line.is_empty()) {
        assert!(saved.lines().any(|kept| kept == line), "{line}\n{saved}");
    }
    let all = level.resolve().unwrap();
    let of = |id: u64| {
        let entity = all.iter().find(|entity| entity.id == id).unwrap();
        entity.components.water.clone().unwrap()
    };
    let sea = of(1);
    assert_eq!((sea.kind, sea.deep), (WaterKind::Sea, 40.0));
    let waves = Waves {
        height: 1.2,
        length: 30.0,
        to: -60.0,
    };
    assert_eq!(sea.waves, Some(waves));
    assert_eq!(of(4), Water::new(WaterKind::River { bed: None }));
    assert!(of(3).digs() && !of(4).digs());
    let copy = of(5);
    assert_eq!((copy.kind, copy.clear), (WaterKind::Lake([6.0; 2]), 1.0));
}

#[test]
fn what_is_wrong_is_said() {
    for (line, message) in [
        ("water", "`sea`, `lake X Z` or `river`"),
        ("water pond", "`sea`, `lake X Z` or `river`"),
        ("water lake 5", "a size"),
        ("water lake 5 0", "lake"),
        ("water river", "needs a `path`"),
        ("water sea bed 3", "bed"),
        ("water sea deep 0", "water depth"),
        ("water sea clear 0", "water clear"),
        ("water sea foam 2", "water foam"),
        ("water sea color -1 0 0", "water colour"),
        ("water sea waves 1", "height and length of waves"),
        ("water sea waves 0 5", "waves"),
        ("water sea waves 3 20", "they break"),
        ("water sea to 40", "to"),
        ("water sea\n  water sea", "twice"),
    ] {
        let error = read(&format!("entity 1 \"A\"\n  {line}\n")).unwrap_err();
        assert!(error.contains(message), "`{line}`: {message}: {error}");
    }
}
