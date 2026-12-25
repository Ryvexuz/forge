//! The navigation lines of the level format: round trips, prefabs and clear errors.

use foundation::vec::Vec3;
use live_link::level_document::*;

fn level(body: &str) -> String {
    format!("BSLEVEL 2\n\nlevel \"Nav\"\n\nworld\n  size 40 12 40\n  gravity 0 -9.81 0\n{body}")
}

fn read(body: &str) -> Result<LevelDocument, String> {
    LevelDocument::from_text(&level(body)).map_err(|error| error.to_string())
}

const SIZES: &str = "  navigation radius 0.4 height 1.8 climb 0.35 slope 50
  navigation giant radius 1.2 height 3 climb 0.6 slope 40 cell 0.3
  nav-area mud cost 4
  nav-area road cost 1
";

#[test]
fn navigation_lines_round_trip_exactly() {
    let text = format!(
        "{SIZES}
prefab guard
  node 1 \"Guard\"
    collider capsule 0.3 1.8 character 70 friction 0.5 bounce 0
    walker speed 3.5 acceleration 12

entity 1 \"Walker\"
  position 1 0.9 2
  collider capsule 0.3 1.8 character 80 friction 0.5 bounce 0
  walker speed 2 acceleration 8 priority 3 size giant

entity 2 \"Jump\"
  nav-link end 0 -2 1.5 one-way area mud cost 2.5

entity 3 \"Ladder\"
  nav-link end 0 3 0

entity 4 \"Bog\"
  nav-volume box 4 1 4 area mud

entity 5 \"Pit\"
  nav-volume box 2 3 2 blocked

entity 6 \"Big guard\"
  copy-of guard
  override 1 walker speed 1 acceleration 12 size giant

entity 7 \"Still guard\"
  copy-of guard
  override 1 without walker
"
    );
    let doc = read(&text).unwrap();
    assert_eq!(doc.world.navigation.len(), 2);
    assert_eq!(doc.world.navigation[0].name, None);
    assert_eq!(doc.world.navigation[0].cell_size(), 0.2);
    assert_eq!(doc.world.navigation[1].cell, Some(0.3));
    assert_eq!(doc.world.nav_areas["mud"], 4.0);

    let saved = doc.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&saved).unwrap(), doc, "{saved}");
    for line in text.lines().filter(|line| !line.is_empty()) {
        assert!(
            saved.lines().any(|kept| kept == line),
            "{line} is in {saved}"
        );
    }
    assert_eq!(
        LevelDocument::from_text(&saved).unwrap().to_text().unwrap(),
        saved
    );

    let all = doc.resolve().unwrap();
    let walker = |id: u64| {
        all.iter()
            .find(|entity| entity.id == id)
            .and_then(|entity| entity.components.walker.clone())
    };
    assert_eq!(walker(6).and_then(|w| w.size), Some("giant".to_owned()));
    assert_eq!(walker(7), None);
}

/// A walker added to one copy only, and taken back again, is kept by the editor.
#[test]
fn copies_keep_their_own_walkers_and_effects() {
    let original = Components {
        walker: Some(Walker::new(2.0)),
        ..Components::default()
    };
    let mut wanted = original.clone();
    wanted.walker = Some(Walker::new(4.0));
    wanted.nav_link = Some(NavLink {
        end: Vec3::X.to_array(),
        one_way: false,
        area: None,
        cost: 0.0,
    });
    wanted.effect = Some(Effect::new("smoke"));
    wanted.reverb = Some(ReverbZone::default());
    let mut change = Override::default();
    change.turn_into(&original, &wanted);
    assert_eq!(change.set.walker, wanted.walker);
    assert_eq!(change.set.nav_link, wanted.nav_link);
    assert_eq!(change.set.effect, wanted.effect);
    assert_eq!(change.set.reverb, wanted.reverb);
    assert!(change.remove.is_empty());
}

#[test]
fn wrong_navigation_lines_say_what_is_wrong() {
    let walker = "entity 1 \"w\"\n  collider capsule 0.3 1.8 character 80\n  walker speed 2\n";
    let with = |world: &str, entity: &str| format!("{world}\n{entity}");
    let one = "  navigation radius 0.4 height 1.8 climb 0.35 slope 50";
    let cases: &[(&str, String)] = &[
        ("no `navigation` line", walker.to_owned()),
        (
            "needs a character or kinematic collider",
            with(one, "entity 1 \"w\"\n  walker speed 2\n"),
        ),
        (
            "needs a character or kinematic collider",
            with(
                one,
                "entity 1 \"w\"\n  collider box 1 1 1 static\n  walker speed 2\n",
            ),
        ),
        (
            "would walk into walls",
            with(
                one,
                "entity 1 \"w\"\n  collider capsule 0.5 1.8 character 80\n  walker speed 2\n",
            ),
        ),
        (
            "would walk into walls",
            with(
                one,
                "entity 1 \"w\"\n  scale 2 2 2\n  collider capsule 0.3 1.8 character 80\n  \
                 walker speed 2\n",
            ),
        ),
        (
            "which the world has no `navigation` line for",
            with(
                one,
                "entity 1 \"w\"\n  collider capsule 0.3 1.8 character 80\n  walker speed 2 size tiny\n",
            ),
        ),
        (
            "has no `nav-area` line",
            with(one, "entity 1 \"j\"\n  nav-link end 1 0 0 area mud\n"),
        ),
        (
            "has no `nav-area` line",
            with(one, "entity 1 \"j\"\n  nav-volume box 1 1 1 area mud\n"),
        ),
        (
            "needs `area NAME` or `blocked`",
            with(one, "entity 1 \"j\"\n  nav-volume box 1 1 1\n"),
        ),
        (
            "only the first `navigation` line",
            format!("{one}\n{one}\n"),
        ),
        (
            "given twice",
            "  navigation a radius 0.4 height 1.8 climb 0.35 slope 50\n  navigation a radius 1 \
             height 2 climb 0.5 slope 45\n"
                .to_owned(),
        ),
        (
            "navigation slope must be from 0 to 89",
            "  navigation radius 0.4 height 1.8 climb 0.35 slope 90\n".to_owned(),
        ),
        (
            "needs a cell of at least",
            "  navigation radius 8 height 3 climb 0.5 slope 45 cell 0.05\n".to_owned(),
        ),
        (
            "`height` is expected",
            "  navigation radius 0.4 climb 0.35\n".to_owned(),
        ),
        (
            "must be from 1 to 1000",
            format!("{one}\n  nav-area mud cost 0.5\n"),
        ),
        (
            "needs a `navigation` line",
            "  nav-area mud cost 2\n".to_owned(),
        ),
    ];
    for (reason, body) in cases {
        let error = read(body).expect_err(body);
        assert!(error.contains(reason), "{body}: {error}");
    }
    let five: String = (0..5)
        .map(|i| format!("  navigation n{i} radius 0.4 height 1.8 climb 0.35 slope 50\n"))
        .collect();
    assert!(read(&five).unwrap_err().contains("at most 4"));
    // A copy is checked with the size it really has.
    let prefab = format!(
        "{one}\nprefab guard\n  node 1 \"Guard\"\n    collider capsule 0.3 1.8 character 70\n    \
         walker speed 3\n\nentity 1 \"big\"\n  scale 3 3 3\n  copy-of guard\n"
    );
    assert!(read(&prefab).unwrap_err().contains("would walk into walls"));
}
