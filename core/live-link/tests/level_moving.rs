//! The lines for joints, vehicles, wheels, ragdolls and what hangs on them: round trips, prefabs and clear errors.

use live_link::level_document::*;

fn read(body: &str) -> Result<LevelDocument, String> {
    let text = format!("BSLEVEL 2\n\nlevel \"Moving\"\n\n{body}");
    LevelDocument::from_text(&text).map_err(|error| error.to_string())
}

const BODY: &str = "  collider box 1 1 1 dynamic 10 friction 0.5 bounce 0\n";

#[test]
fn joints_and_vehicles_round_trip_exactly() {
    let text = format!(
        "prefab chain
  node 1 \"Hook\"
    collider sphere 0.1 kinematic friction 0.5 bounce 0
  node 2 \"Link\"
    parent 1
    collider sphere 0.1 dynamic 1 friction 0.5 bounce 0
    joint ball to 1 at 0 0.2 0 axis 0 1 0 swing 40 twist -10 20

entity 1 \"Door\"
{BODY}  joint hinge at -0.5 0 0 axis 0 1 0 limits -90 0 spring 0 1.5 1 force 200 break 900 break-torque 400

entity 2 \"Fan\"
{BODY}  joint hinge to 1 axis 0 0 1 motor 360 20 touch

entity 3 \"Lift\"
{BODY}  joint slider axis 0 1 0 limits 0 4.5 motor -1 5000

entity 4 \"Lamp\"
{BODY}  joint rope at 0 0.5 0 end 0 3 0

entity 5 \"Bed\"
{BODY}  joint spring to 1 at 0 0.5 0 end 0 2 0 length 1.5 hertz 2 damping 0.25

entity 6 \"Weld\"
  joint fixed of 1 to 2 break 50

entity 7 \"Two links\"
  copy-of chain
  override 2 joint rope to 1 end 0 0.4 0 length 2

entity 8 \"Car\"
  collider box 1.8 0.6 4 dynamic 1200 friction 0.5 bounce 0
  vehicle force 6000 top 40 brake 9000 steer 30 grip 1.2 drag 0.5

entity 9 \"Front left\"
  parent 8
  wheel radius 0.35 travel 0.2 hertz 1.6 damping 0.5 steered driven

entity 10 \"Rear left\"
  parent 8
  wheel radius 0.35 travel 0.2 hertz 1.6 damping 0.5 braked

entity 11 \"Guard\"
  ragdoll mass 95

entity 12 \"Body\"
  ragdoll limp

entity 13 \"Both\"
  ragdoll mass 40.5 limp

entity 14 \"Sword\"
  parent 11
  parent-joint \"hand \\\"r\\\"\"
  grip \"hand.l\" at 0 0.1 -0.3
  grip \"hand.r\" at 0 -0.1 0 degrees 0 90 0

entity 16 \"Racing car\"
  collider box 1.8 0.6 4 dynamic 900 friction 0.5 bounce 0
  vehicle force 9000 top 80 brake 20000 steer 25 grip 1.6 drag 0.6 down 1.5 lock 0.8 gears 6

entity 17 \"Balloon\"
  collider sphere 0.5 dynamic 1 friction 0.5 bounce 0
  falling drag 0.8 spin-drag 2 gravity -0.1 center 0 -0.4 0 hold z hold-turn x z

entity 18 \"Plain\"
  collider sphere 0.5 dynamic 1 friction 0.5 bounce 0
  falling

entity 15 \"Lamp in a hand\"
  parent 12
  copy-of chain
  override 1 parent-joint \"hand.l\"
"
    )
    // Links of a change to a copy name entities of the level.
    .replace("override 2 joint rope to 1", "override 2 joint rope to 5");
    let doc = read(&text).unwrap();
    let saved = doc.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&saved).unwrap(), doc, "{saved}");
    for line in text.lines().filter(|line| !line.is_empty()) {
        assert!(
            saved.lines().any(|kept| kept == line),
            "{line} is in {saved}"
        );
    }
    let all = doc.resolve().unwrap();
    let link = all.iter().find(|entity| entity.name == "Link").unwrap();
    assert_eq!(link.components.joint.as_ref().unwrap().to, Some(5));
    let wheel = all.iter().find(|entity| entity.id == 9).unwrap();
    let wheel = wheel.components.wheel.unwrap();
    assert!(wheel.steered && wheel.driven && !wheel.braked);
}

#[test]
fn links_inside_a_prefab_lead_to_the_same_copy() {
    let doc = read(
        "prefab chain
  node 1 \"Hook\"
    collider sphere 0.1 static
  node 2 \"Link\"
    parent 1
    collider sphere 0.1 dynamic 1
    joint ball of 2 to 1

entity 4 \"A\"
  copy-of chain

entity 9 \"B\"
  copy-of chain
",
    )
    .unwrap();
    let all = doc.resolve().unwrap();
    let links = all.iter().filter_map(|entity| {
        let joint = entity.components.joint.as_ref()?;
        assert_eq!((joint.to, joint.of), (entity.parent, Some(entity.id)));
        entity.parent
    });
    assert_eq!(links.collect::<Vec<_>>(), [4, 9]);
}

#[test]
fn a_joint_reads_back_what_it_writes() {
    let guide = Guide {
        axis: [0.0, 0.6, 0.8],
        limits: Some([-1.0 / 3.0, 45.0]),
        drive: Some(Drive::Motor {
            speed: -30.0,
            force: 1.0e6,
        }),
    };
    let joint = Joint {
        of: Some(1 << 60),
        to: Some(3),
        at: [0.1, 0.2, 0.3],
        break_torque: Some(7.0),
        touch: true,
        ..Joint::new(JointKind::Hinge(guide))
    };
    assert_eq!(Joint::from_text(&joint.write()).unwrap(), joint);
    assert!(Joint::from_text("fixed at 1 2").is_err());
    assert!(Joint::from_text("fixed break 0").is_err());
    assert!(Joint::from_text("fixed loosely").is_err());
}

#[test]
fn mistakes_are_explained() {
    let one = |lines: &str| format!("entity 1 \"One\"\n{lines}");
    let joint = |line: &str| one(&format!("{BODY}  joint {line}\n"));
    for (text, why) in [
        (joint("glue"), "not a kind of joint"),
        (joint("hinge"), "`axis` is expected"),
        (joint("hinge axis 0 0 0"), "axis must not be zero"),
        (
            joint("hinge axis 0 1 0 limits 20 -20"),
            "the smaller one first",
        ),
        (joint("hinge axis 0 1 0 limits 0 270"), "from -180 to 180"),
        (joint("hinge axis 0 1 0 spring 0 0 1"), "hertz"),
        (joint("rope end 0 1 0 length 0"), "length"),
        (
            joint("fixed to 7"),
            "joined to entity 7, which does not exist",
        ),
        (joint("fixed of 1 to 1"), "joined to itself"),
        (one("  joint fixed\n"), "needs a collider to hold"),
        (one("  vehicle\n"), "needs a dynamic collider"),
        (
            one("  collider box 1 1 1 static\n  vehicle\n"),
            "needs a dynamic collider",
        ),
        (one("  wheel\n"), "right below a vehicle"),
        (one("  falling drag 1\n"), "needs a dynamic collider"),
        (one(&format!("{BODY}  falling drag -1\n")), "drag"),
        (
            one(&format!("{BODY}  falling hold\n")),
            "needs some of x y z",
        ),
        (
            one(&format!("{BODY}  falling gravity inf\n")),
            "must be finite",
        ),
        (one(&format!("{BODY}  vehicle steer 100\n")), "from 0 to 80"),
        (one(&format!("{BODY}  vehicle lock 2\n")), "from 0 to 1"),
        (one(&format!("{BODY}  vehicle gears 13\n")), "from 0 to 12"),
        (
            one(&format!("{BODY}  vehicle gears -1\n")),
            "gears cannot be",
        ),
        (
            one(&format!(
                "{BODY}  vehicle\n\nentity 2 \"Wheel\"\n  parent 1\n  collider sphere 1 dynamic 1\n  wheel\n"
            )),
            "must not have a collider",
        ),
        (one("  ragdoll mass 0\n"), "ragdoll mass"),
        (
            one(&format!("{BODY}  breakable chunks 4\n  ragdoll\n")),
            "only be one of the two",
        ),
        (one("  parent-joint \"hand\"\n"), "but has no parent"),
        (one("  grip \"hand.r\"\n"), "at"),
        (
            one("  grip \"hand.r\" at 0 0 0\n  grip \"hand.r\" at 0 1 0\n"),
            "has two grips",
        ),
        (
            one(&format!(
                "{BODY}\nentity 2 \"Car\"\n  parent 1\n  parent-joint \"hand\"\n{BODY}  vehicle\n"
            )),
            "which vehicles and wheels cannot",
        ),
        (
            "prefab p\n  node 1 \"Root\"\n    parent-joint \"hand\"\n".to_owned(),
            "but has no parent",
        ),
    ] {
        let error = read(&text).expect_err(&text);
        assert!(error.contains(why), "{error} should say {why}");
    }
}
