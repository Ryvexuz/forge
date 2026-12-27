//! The lines of paths: round trips, prefabs and clear errors.

use live_link::level_document::*;

const HEAD: &str = "BSLEVEL 2

level \"Roads\"

terrain
  size 200
  layer Grass
  layer Gravel
";

fn read(body: &str) -> Result<LevelDocument, String> {
    let zeros = "0".repeat(64);
    let asset = |name: &str, kind: &str, file: &str| {
        format!("asset {name} {kind} \"{file}\"\n  sha256 {zeros}\n  bytes 10\n\n")
    };
    let assets = [
        asset("asphalt", "texture", "asphalt.png"),
        asset("bumps", "texture", "bumps.jpg"),
        asset("fence", "model", "fence.glb"),
        asset("stones", "material", "stones.bsmat"),
    ];
    let text = format!("{HEAD}\n{}{body}", assets.concat());
    let level = LevelDocument::from_text(&text).map_err(|error| error.to_string())?;
    level.validate().map_err(|error| error.to_string())?;
    Ok(level)
}

const ROADS: &str = "prefab lamp
  node 1 \"Lamp\"
  node 2 \"Track\"
    parent 1
    path width 1
    point 0 0 0
    point 0 0 -5

entity 1 \"Road\"
  path closed width 6
  point 0 0 0
  point 40 2 -10 corner width 5
  point 90 2.5 -60 in -5 0 2 out 6 0 -2 width 8 roll 4
  point 0 0 -80 roll -90
  road shape 6 wider 1 paint Gravel texture asphalt normal bumps material stones tile 3 5 color 1 0.5 1 roughness 0.7 thick 0.4 friction 0.8
  along model fence material stones every 2.5 gaps 1 2 side 4 up 0.1 turn 90 size 1.5 fit ground upright bend not-solid
  along copy-of lamp every 20

entity 2 \"Trail\"
  path width 1.5
  point 0 0 0
  point 1 0 0
  road follow paint Gravel bare

entity 3 \"Bridge\"
  path width 4
  point 0 5 0
  point 30 5 0
  road free tile 0 4 color 1 1 1 roughness 0.9 thick 0.5 friction 0.5

entity 4 \"Bus\"
  rides 1 speed -8 start 12 back turned

entity 5 \"Camera\"
  rides 1 speed 3 near player facing

entity 6 \"Copy\"
  copy-of lamp
  override 2 path width 2
  override 2 point 0 0 0
  override 2 point 3 0 0
  override 2 rides 1 speed 3 again
";

#[test]
fn paths_round_trip() {
    let level = read(ROADS).unwrap();
    let saved = level.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&saved).unwrap(), level, "{saved}");
    for line in ROADS.lines().filter(|line| !line.is_empty()) {
        assert!(saved.lines().any(|kept| kept == line), "{line}\n{saved}");
    }
    let used = level.used_assets();
    assert!(
        used.is_superset(&["asphalt", "bumps", "fence", "stones"].into()),
        "{used:?}"
    );

    let all = level.resolve().unwrap();
    let of = |id: u64| {
        &all.iter()
            .find(|entity| entity.id == id)
            .unwrap()
            .components
    };
    let road = of(1).path.as_ref().unwrap();
    assert!(road.closed && road.lays());
    assert_eq!(road.points[1].bend, Bend::Corner);
    assert_eq!(road.rows[1].what, InRow::Prefab("lamp".to_owned()));
    assert!(road.rows[0].bend);
    let solid = [Solid::Not, Solid::Exact];
    assert_eq!([road.rows[0].solid, road.rows[1].solid], solid);
    assert!(!of(2).path.as_ref().unwrap().lays());
    let rides = of(5).rides.as_ref().unwrap();
    assert_eq!((rides.path, rides.turns), (1, RideTurn::Near));
    let copy = of(prefab_child_id(6, 2));
    assert_eq!(copy.path.as_ref().unwrap().points[1].at, [3.0, 0.0, 0.0]);
    // Outside of its prefab, a node can only name entities.
    assert_eq!(copy.rides.as_ref().unwrap().path, 1);
}

/// What can be left out is as the document says.
#[test]
fn short_lines_mean_the_usual_things() {
    let level = read(
        "entity 1 \"Road\"\n  path\n  point 0 0 0\n  point 0 0 -9\n  road follow\n  along model fence every 3\n",
    )
    .unwrap();
    let all = level.resolve().unwrap();
    let path = all[0].components.path.as_ref().unwrap();
    assert_eq!(path.width, 4.0);
    assert_eq!(path.road, Some(Road::new(Lies::Follow)));
    let fence = PathRow::new(InRow::Model("fence".to_owned()), 3.0);
    assert_eq!(path.rows, [fence]);
}

#[test]
fn what_is_wrong_is_said() {
    let path = "entity 1 \"A\"\n  path\n  point 0 0 0\n  point 0 0 -9\n";
    let with = |line: &str| format!("{path}  {line}\n");
    let many = " point 1 1 1\n point 2 2 2\n".repeat(2_050);
    let rows = "  along model fence every 1\n".repeat(17);
    for (body, message) in [
        (
            "entity 1 \"A\"\n  point 0 0 0\n".to_owned(),
            "`point` needs a `path` line above it",
        ),
        (
            "entity 1 \"A\"\n  path\n  point 0 0 0\n".to_owned(),
            "at least 2 are needed",
        ),
        (
            "entity 1 \"A\"\n  path closed\n  point 0 0 0\n  point 1 0 0\n".to_owned(),
            "at least 3 are needed",
        ),
        (
            "entity 1 \"A\"\n  path width 0\n  point 0 0 0\n  point 1 0 0\n".to_owned(),
            "path width",
        ),
        (with("point 0 0 -9"), "two points next to each other"),
        (with("point 1 0 0 in 1 0 0"), "out"),
        (with("point 1 0 0 roll 400"), "roll"),
        (
            with("road under"),
            "`follow` the ground, `shape` it or be `free` of it",
        ),
        (with("road follow\n  road follow"), "twice"),
        (with("road shape -1"), "road edges"),
        (with("road follow bare"), "nothing is there"),
        (with("road free paint Gravel"), "leaves the ground as it is"),
        (with("road follow paint Mud"), "no layer of the ground"),
        (with("road follow texture fence"), "fence"),
        (with("road follow texture mud"), "mud"),
        (with("road follow material fence"), "fence"),
        (
            with("along model fence material asphalt every 3"),
            "asphalt",
        ),
        (
            with("along copy-of fence material stones every 3"),
            "its own models",
        ),
        (with("road follow tile 1 0"), "road picture"),
        (
            with("along fence every 3"),
            "`model ASSET` or `copy-of PREFAB`",
        ),
        (with("along model fence"), "every"),
        (with("along model asphalt every 3"), "asphalt"),
        (with("along copy-of lamp every 3"), "which is no prefab"),
        (with("along model fence every 0.01"), "at least 0.05 m"),
        (with("rides 9 speed 3"), "entity 9, which does not exist"),
        (with("rides 1 speed 3 facing"), "it is `near` nothing"),
        (
            with("rides 1 speed 3 back near player"),
            "neither `again` nor `back`",
        ),
        (
            with("rides 1 speed 3\n  collider box 1 1 1 static"),
            "has to be `kinematic`",
        ),
        (
            with("along model fence every 3 solid-box"),
            "only for what bends",
        ),
        (format!("{path}{many}"), "points of a path"),
        (format!("{path}{rows}"), "rows along a path"),
    ] {
        let error = read(&body).unwrap_err();
        assert!(error.contains(message), "{message}: {error}");
    }
    let bent = "prefab lamp\n  node 1 \"Lamp\"\n\n";
    for word in ["bend", "not-solid"] {
        let body = format!(
            "{bent}{}",
            with(&format!("along copy-of lamp every 3 {word}"))
        );
        let error = read(&body).unwrap_err();
        assert!(error.contains("prefab along a path"), "{error}");
    }
}
