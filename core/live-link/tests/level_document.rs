//! Level format version 2: round trips, prefabs, conversion, asset checks and hostile input.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use foundation::quat::Quat;
use foundation::rng::Rng;
use foundation::sha256::sha256_hex;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use live_link::level::{LevelEntity, LevelEntityKind, LevelError, PlayableLevel, SculptStamp};
use live_link::level_document::*;

/// A level that uses every feature, in the exact form `to_text` writes.
fn sample() -> String {
    format!(
        r##"BSLEVEL 2

level "Key \"and\" door"

world
  size 40 12 40
  gravity 0 -9.81 0
  wind 2 0 -0.5
  sky-top 0.1 0.2 0.3
  sky-horizon 0.4 0.5 0.6
  sky-ambient 0.25
  sky-texture dusk
  sky-air 2 density 0.5 clouds 0.75 clouds-from 900 clouds-high 2000 ice 0.375 above 250 stars 0.5 land 0.25 0.5 0.125 moon 7.5 moonlight 2 moon-from 0.5 1 -0.25 moon-color 1 0.5 0.25 moon-size 2 moon-full
  bounce 0.75
  mirrors 0.5
  sun -0.4 -1 -0.3 color 1 0.9 0.8 intensity 3 shadows
  fog 0.5 0.5 0.6 density 0.02 start 10
  mist 0.02 height 4 floor -1.5 forward 0.25 color 0.9 0.8 0.7
  look natural exposure 1.5 white 3200 adapt 0.5 stops -2 3 even 0.25 0.125
  finish colors evening exposure 1.5 warmth -0.25 table 0.75 shutter 0.5 dark 0.5 0.75 1.25
  parts 64 reach 200 far 900 memory 512
  layer day
  layer night off
  remember
  property time-limit number 90.5

terrain
  size 40
  height-scale 4
  surface moss
  stamp 1 0 -2 radius 3 raise 0.5
  heights 3 2
  row 0 0 0.1 0.2
  row 1 1e-7 -0.25 0.333

asset blaze effect "effects/blaze.bsfx"
  sha256 {zero}
  bytes 11

asset ding sound "sounds/ding.wav"
  sha256 {zero}
  bytes 12

asset door script "scripts/door.luau"
  sha256 {zero}
  bytes 34

asset dusk texture "textures/dusk sky.png"
  sha256 {zero}
  bytes 56

asset evening color-table "tables/evening.cube"
  sha256 {zero}
  bytes 57

asset gate model "models/gate.glb"
  sha256 {zero}
  bytes 78

asset guard mind "minds/guard.bsmind"
  sha256 {zero}
  bytes 80

asset stain decal "decals/stain.bsdecal"
  sha256 {zero}
  bytes 79

asset swing animation "models/swing.bsanim"
  sha256 {zero}
  bytes 90

prefab door
  node 1 "Door"
    collider box 2 3 0.25 static friction 0.5 bounce 0
    script door
    param handle entity 2
    param key text "blue"
    hidden
    tags door
    property locked bool true
  node 2 "Handle"
    parent 1
    position 0.5 1 0
    model gate animation "Turn"
    light spot 5 20 35 color 1 0.5 0 intensity 2 shadows
    effect blaze amount 2 size 0.5 speed 1.5 tint 1 0.5 0.25 0.75
    decal stain size 2 picture 3 tint 0.5 1 1 0.5
    sound ding volume 0.5 pitch 1 range 8 loop autoplay

entity 1 "Spieler Größe"
  position 0 1 5
  rotation 0 0.70710677 0 0.70710677
  scale 1 2 1
  collider capsule 0.4 1.8 kinematic friction 0 bounce 0 offset 0 0.9 0
  spawn player
  mind guard
  senses sight 30 hearing 0 of player loud
  tags hero player

entity 2 "Eye"
  parent 1
  position 0 1.6 0
  collider capsule 0.3 1.7 character 70 friction 0.5 bounce 0
  camera fov 70 near 0.1 far 500 focus 2.5 stop 1.4 blades 7 active

entity 3 "Blue door"
  position 0 0 -4
  layer night
  copy-of door
  override 1 without hidden
  override 1 param key text "red"
  override 1 param speed number 2
  override 2 without light
  override 2 without effect
  override 2 without decal
  override 2 position 0 2 0
  override 2 collider sphere 0.5 dynamic 2 friction 0.5 bounce 0.25
  override 2 hidden
  override 2 tags shiny

entity 9 "Rock"
  always
  model gate graph swing
  collider mesh gate static friction 0.5 bounce 0
  light point 4 color 1 1 1 intensity 1 size 0.3 shadows
  effect blaze
  decal stain
  property look asset gate
  property note text "two\nlines # not a comment"
  property opens entity 3
  property up vec3 0 1 0
"##,
        zero = "0".repeat(64)
    )
}

#[test]
fn text_round_trips_without_loss_and_is_stable() {
    let text = sample();
    let doc = LevelDocument::from_text(&text).unwrap();
    assert_eq!(
        doc.to_text().unwrap(),
        text,
        "the sample is the canonical text"
    );
    assert_eq!(doc.name, "Key \"and\" door");
    assert_eq!(doc.entities[&1].name, "Spieler Größe");
    assert_eq!(doc.next_entity_id(), Some(10));
    let field = doc.terrain.as_ref().unwrap().heightfield.as_ref().unwrap();
    assert_eq!(field.heights, [0.0, 0.1, 0.2, 1e-7, -0.25, 0.333]);

    // Line endings, comments, blank lines and indentation carry no meaning.
    let loose: String = text
        .lines()
        .enumerate()
        .map(|(i, line)| match i {
            0 => format!("{line}\r\n"),
            _ => format!("\t{} # a comment\r\n\r\n", line.trim_start()),
        })
        .collect();
    assert_eq!(LevelDocument::from_text(&loose).unwrap(), doc);
}

#[test]
fn plants_are_kept_exactly_and_checked() {
    let text = "BSLEVEL 2\n\nlevel \"Wood\"\n\nterrain\n  size 300\n  layer grass\n  plant Blades on grass\n  plant Pine model pine on grass every 7 size 0.7 1.4 slope 5 30 heights -10 400 groups 60 0.4 leans 0.2 sink 0.1 color 1 0.9 0.8 varied 0.4 sway 0.5 reach 900 no-shadows solid 0.25 4\n  clear 12.5 -40 radius 6\n  clear 0 0 radius 2.5 of Pine\n\nasset pine model \"pine.glb\"\n  sha256 0000000000000000000000000000000000000000000000000000000000000000\n  bytes 1\n";
    let doc = LevelDocument::from_text(text).unwrap();
    let plants = &doc.terrain.as_ref().unwrap().plants;
    let blades = Plant {
        on: Some("grass".into()),
        ..Plant::blades("Blades")
    };
    assert_eq!(plants[0], blades);
    let pine = Plant {
        on: Some("grass".into()),
        every: 7.0,
        size: [0.7, 1.4],
        slope: [5.0, 30.0],
        heights: Some([-10.0, 400.0]),
        groups: 60.0,
        gaps: 0.4,
        leans: 0.2,
        sink: 0.1,
        color: [1.0, 0.9, 0.8],
        varied: 0.4,
        sway: 0.5,
        reach: 900.0,
        shadows: false,
        solid: Some(Trunk {
            radius: 0.25,
            height: 4.0,
        }),
        ..Plant::of("Pine", "pine")
    };
    assert_eq!(plants[1], pine);
    let clear = |at: [f32; 2], radius: f32, of: Option<&str>| Clearing {
        at,
        radius,
        of: of.map(String::from),
    };
    let clearings = &doc.terrain.as_ref().unwrap().clearings;
    let expected = [
        clear([12.5, -40.0], 6.0, None),
        clear([0.0; 2], 2.5, Some("Pine")),
    ];
    assert_eq!(clearings[..], expected);
    let saved = doc.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&saved).unwrap(), doc);
    assert!(doc.used_assets().contains("pine"));
    for (change, problem) in [
        ("plant Pine on grass", "given twice"),
        ("plant Fern on moss", "no layer of the ground"),
        ("plant Fern model fern", "not listed"),
        ("plant Fern every 0.01", "at least 0.05 m apart"),
        ("plant Fern every 0.1 reach 101", "reach at most"),
        ("plant Fern every 0.2 solid 0.1 1", "at least 0.5 m apart"),
        ("plant Fern size 2 1", "smaller than the smallest"),
        ("plant Fern leans 1.5", "must be 0 to 1"),
        (
            "plant Fern material moss",
            "materials in the file of their model",
        ),
        ("clear 0 0", "`radius` is missing"),
        ("clear 0 0 radius 0", "radius of a clearing"),
        ("clear 0 0 radius 501", "at most 500 m"),
        ("clear 0 0 radius 1 of Fern", "no plant of the ground"),
    ] {
        let text = text.replace("\n\nasset", &format!("\n  {change}\n\nasset"));
        let error = LevelDocument::from_text(&text).unwrap_err().to_string();
        assert!(error.contains(problem), "{change}: {error}");
    }
}

#[test]
fn ground_layers_and_their_mix_are_kept_exactly() {
    let text = "BSLEVEL 2\n\nlevel \"Ground\"\n\nterrain\n  size 30\n  layer grass\n  layer rock tile 2.5 color 0.5 0.4 0.3 roughness 0.7 texture rock normal rock_n\n  mix 3 2\n  mix-row 0 ff0000FF807f\n  mix-row 1 ff00ff00ff00\n\nasset rock texture \"rock.png\"\n  sha256 0000000000000000000000000000000000000000000000000000000000000000\n  bytes 1\n\nasset rock_n texture \"rock_n.png\"\n  sha256 0000000000000000000000000000000000000000000000000000000000000000\n  bytes 1\n";
    let doc = LevelDocument::from_text(text).unwrap();
    let terrain = doc.terrain.as_ref().unwrap();
    assert_eq!(terrain.layers[0], GroundLayer::new("grass"));
    let rock = &terrain.layers[1];
    assert_eq!((rock.tile, rock.color), (2.5, [0.5, 0.4, 0.3]));
    assert_eq!(rock.normal.as_deref(), Some("rock_n"));
    let mix = terrain.mix.as_ref().unwrap();
    assert_eq!((mix.ncols, mix.nrows), (3, 2));
    assert_eq!(
        mix.shares,
        [255, 0, 0, 255, 128, 127, 255, 0, 255, 0, 255, 0]
    );
    let saved = doc.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&saved).unwrap(), doc);
    assert!(saved.contains("mix-row 0 ff0000ff807f\n"), "{saved}");
}

#[test]
fn layers_say_what_the_ground_is_like_to_touch() {
    let asset = |name: &str, kind: &str| {
        let hash = "0".repeat(64);
        let end = match kind {
            "effect" => "bsfx",
            "material" => "bsmat",
            _ => "wav",
        };
        format!("\nasset {name} {kind} \"{name}.{end}\"\n  sha256 {hash}\n  bytes 1\n")
    };
    let ground = "BSLEVEL 2\n\nlevel \"Ground\"\n\nterrain\n  size 30\n  layer grass\n";
    let wet = "  layer mud material swamp friction 0.3 bounce 0.1 grip 0.4 step squelch hit splat dust drops\n";
    let files = [
        ("squelch", "sound"),
        ("splat", "sound"),
        ("drops", "effect"),
        ("swamp", "material"),
    ];
    let files: String = files.iter().map(|(name, kind)| asset(name, kind)).collect();
    let doc = LevelDocument::from_text(&format!("{ground}{wet}{files}")).unwrap();
    let [grass, mud] = &doc.terrain.as_ref().unwrap().layers[..] else {
        panic!("two layers");
    };
    assert_eq!(
        (grass.friction, grass.bounce, grass.tyre_grip()),
        (0.5, 0.0, 1.0)
    );
    assert_eq!((mud.friction, mud.bounce, mud.tyre_grip()), (0.3, 0.1, 0.4));
    let names = [&mud.step, &mud.hit, &mud.dust].map(Option::as_deref);
    assert_eq!(names, ["squelch", "splat", "drops"].map(Some));
    assert_eq!(mud.material.as_deref(), Some("swamp"));
    assert_eq!(doc.used_assets().len(), 4);
    let saved = doc.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&saved).unwrap(), doc);
    // What is as usual is not written, so that older levels stay as they are.
    let plain = saved.lines().find(|line| line.contains("layer grass"));
    assert!(plain.unwrap().ends_with("roughness 0.9"), "{saved}");
    for (change, problem) in [
        ("friction -1", "friction"),
        ("bounce 1.5", "bounce must be 0 to 1"),
        ("grip -0.1", "grip"),
        ("step drops", "drops"),
        ("dust splat", "splat"),
        ("dust nothing", "nothing"),
    ] {
        let text = format!("{ground}  layer mud {change}\n{files}");
        let error = LevelDocument::from_text(&text).unwrap_err().to_string();
        assert!(error.contains(problem), "{change}: {error}");
    }
}

#[test]
fn degrees_are_accepted_and_saved_as_a_quaternion() {
    let text = "BSLEVEL 2\nlevel \"a\"\nentity 1 \"b\"\nrotation-degrees 0 90 0\n";
    let doc = LevelDocument::from_text(text).unwrap();
    let expected = Quat::from_axis_angle(Vec3::Y, std::f32::consts::FRAC_PI_2);
    assert!(
        doc.entities[&1]
            .transform
            .rotation
            .approx_eq_rotation(expected, 1e-6)
    );
    assert_eq!(
        LevelDocument::from_text(&doc.to_text().unwrap()).unwrap(),
        doc
    );
}

#[test]
fn one_changed_field_changes_one_line() {
    let before = sample();
    let mut doc = LevelDocument::from_text(&before).unwrap();
    doc.entities.get_mut(&9).unwrap().transform.translation.x = 2.5;
    let after = doc.to_text().unwrap();
    let old: Vec<_> = before.lines().collect();
    let added: Vec<_> = after.lines().filter(|line| !old.contains(line)).collect();
    assert_eq!(added, ["  position 2.5 0 0"]);
    assert_eq!(after.lines().count(), old.len() + 1);
}

#[test]
fn prefabs_unfold_with_overrides_for_one_copy_only() {
    let mut doc = LevelDocument::from_text(&sample()).unwrap();
    doc.entities.insert(
        4,
        Entity {
            content: Content::Instance(PrefabInstance {
                prefab: "door".into(),
                ..PrefabInstance::default()
            }),
            ..Entity::new("Plain door", Components::default())
        },
    );
    let all = doc.resolve().unwrap();
    assert!(all.windows(2).all(|pair| pair[0].id < pair[1].id));
    let by_id: BTreeMap<_, _> = all.iter().map(|e| (e.id, e)).collect();
    assert_eq!(all.len(), 7);

    let (changed, plain) = (by_id[&3], by_id[&4]);
    let params = |e: &ResolvedEntity| e.components.script.clone().unwrap().params;
    assert_eq!(changed.name, "Blue door");
    assert_eq!(changed.transform.translation, Vec3::new(0.0, 0.0, -4.0));
    assert_eq!(params(changed)["key"], Value::Text("red".into()));
    assert_eq!(params(changed)["speed"], Value::Number(2.0));
    assert_eq!(params(plain)["key"], Value::Text("blue".into()));
    assert!(!params(plain).contains_key("speed"));

    // A reference to a prefab node points at this copy's own child.
    let (changed_child, plain_child) = (prefab_child_id(3, 2), prefab_child_id(4, 2));
    assert_eq!(params(changed)["handle"], Value::Entity(changed_child));
    assert_eq!(params(plain)["handle"], Value::Entity(plain_child));
    let (changed, plain) = (by_id[&changed_child], by_id[&plain_child]);
    assert_eq!((changed.parent, plain.parent), (Some(3), Some(4)));
    assert!(changed.components.light.is_none() && plain.components.light.is_some());
    assert!(
        changed.components.model.is_some(),
        "untouched components stay"
    );
    assert_eq!(changed.transform.translation.y, 2.0);
    assert_eq!(plain.transform.translation.y, 1.0);
    assert!(changed.components.tags.contains("shiny"));

    // A level entity may point at a prefab child, but not at one that is not there.
    let rock = |doc: &mut LevelDocument, id| {
        let Content::Own(c) = &mut doc.entities.get_mut(&9).unwrap().content else {
            unreachable!()
        };
        let c = std::sync::Arc::make_mut(c);
        c.properties.insert("opens".into(), Value::Entity(id));
    };
    rock(&mut doc, plain_child);
    doc.validate().unwrap();
    rock(&mut doc, prefab_child_id(4, 7));
    assert!(doc.validate().is_err());
}

#[test]
fn spawning_a_prefab_gives_the_root_first() {
    let doc = LevelDocument::from_text(&sample()).unwrap();
    let mut next = FIRST_RUNTIME_ENTITY_ID;
    let parts = doc
        .instantiate(
            &PrefabInstance {
                prefab: "door".into(),
                ..PrefabInstance::default()
            },
            77,
            &mut |_| {
                next += 1;
                next
            },
            Transform::IDENTITY,
        )
        .unwrap();
    let ids: Vec<_> = parts.iter().map(|part| (part.id, part.parent)).collect();
    assert_eq!(ids, [(77, None), (FIRST_RUNTIME_ENTITY_ID + 1, Some(77))]);
}

#[test]
fn version_1_levels_load_and_convert() {
    let mut old = PlayableLevel::new("Old but gold");
    old.player_spawn = [1.0, 2.0, 3.0];
    old.sculpt_stamps.push(SculptStamp {
        center: [1.0, 0.0, 1.0],
        radius: 2.0,
        delta_y: 0.5,
    });
    for (id, kind, speed) in [
        (5, LevelEntityKind::Crystal, 0.0),
        (u64::MAX - 1, LevelEntityKind::PatrolDrone, 3.5),
        (1, LevelEntityKind::Prop, 0.0),
    ] {
        old.entities.push(LevelEntity {
            id,
            name: format!("e{}", kind.as_str()),
            kind,
            pos: [4.0, 5.0, 6.0],
            yaw: 0.5,
            speed,
        });
    }
    let text = old.to_text().unwrap();
    assert!(
        PlayableLevel::from_text(&text).is_ok(),
        "version 1 still loads as before"
    );
    let doc = LevelDocument::from_text(&text).unwrap();
    assert_eq!(doc.name, "Old but gold");
    let terrain = doc.terrain.as_ref().unwrap();
    assert_eq!(
        (terrain.surface.as_str(), terrain.stamps.len()),
        ("alpine", 1)
    );

    let own = |id: u64| match &doc.entities[&id].content {
        Content::Own(components) => components,
        Content::Instance(_) => unreachable!(),
    };
    assert!(own(5).tags.contains("crystal"));
    assert!(own(1).tags.contains("prop"));
    // The id that is too large gets the smallest free one, the player start the next.
    assert!(own(2).tags.contains("drone"));
    assert_eq!(own(2).properties["speed"], Value::Number(3.5));
    assert_eq!(own(3).spawn.as_deref(), Some("player"));
    assert_eq!(
        doc.entities[&3].transform.translation,
        Vec3::new(1.0, 2.0, 3.0)
    );
    let expected = Quat::from_axis_angle(Vec3::Y, 0.5);
    assert_eq!(doc.entities[&5].transform.rotation, expected);

    let again = LevelDocument::from_text(&doc.to_text().unwrap()).unwrap();
    assert_eq!(again, doc);
    // The old reader names the version instead of guessing.
    assert_eq!(
        PlayableLevel::from_text(&doc.to_text().unwrap()),
        Err(LevelError::UnsupportedVersion(2))
    );
}

/// A project folder that is removed when the test ends.
struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("bslevel2-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("project")).unwrap();
        Self(root)
    }

    fn root(&self) -> PathBuf {
        self.0.join("project")
    }

    fn write(&self, path: &str, data: &[u8]) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn with_asset(asset: Asset) -> LevelDocument {
    let mut doc = LevelDocument::new("assets");
    doc.assets.insert("it".into(), asset);
    doc
}

fn only_problem(doc: &LevelDocument, project: &Project) -> String {
    let problems = doc.verify_assets(&project.root());
    assert_eq!(problems.len(), 1, "{problems:?}");
    problems[0].to_string()
}

#[test]
fn assets_must_match_their_size_and_hash() {
    let project = Project::new("hash");
    project.write("scripts/a.luau", b"return 1");
    let asset = Asset::from_file(&project.root(), AssetKind::Script, "scripts/a.luau").unwrap();
    assert_eq!(asset.sha256, sha256_hex(b"return 1"));
    let doc = with_asset(asset);
    assert!(doc.verify_assets(&project.root()).is_empty());
    assert_eq!(doc.read_asset(&project.root(), "it").unwrap(), b"return 1");
    assert!(doc.read_asset(&project.root(), "other").is_err());

    project.write("scripts/a.luau", b"return 2");
    assert!(only_problem(&doc, &project).contains("has changed"));
    assert!(doc.read_asset(&project.root(), "it").is_err());
    project.write("scripts/a.luau", b"return 1 -- longer");
    assert!(only_problem(&doc, &project).contains("the level expects 8"));
    fs::remove_file(project.root().join("scripts/a.luau")).unwrap();
    assert!(only_problem(&doc, &project).contains("scripts/a.luau"));
    fs::create_dir(project.root().join("scripts/a.luau")).unwrap();
    assert!(only_problem(&doc, &project).contains("not a regular file"));
}

#[test]
fn asset_paths_stay_inside_the_project_on_every_system() {
    let good = Asset {
        kind: AssetKind::Script,
        path: "scripts/a.luau".into(),
        sha256: "0".repeat(64),
        bytes: 1,
    };
    with_asset(good.clone()).validate().unwrap();
    for path in [
        "",
        "/etc/a.luau",
        "../a.luau",
        "a/../../b.luau",
        "a/../b.luau",
        "./a.luau",
        "a//b.luau",
        "C:/a.luau",
        "C:a.luau",
        "\\\\host\\a.luau",
        "a\\b.luau",
        "a\0.luau",
        "a:b.luau",
        "con.luau",
        "x/LPT1.luau",
        "a./b.luau",
        " a.luau",
        "a\n.luau",
        "a.exe",
        "a",
        "luau",
    ] {
        let doc = with_asset(Asset {
            path: path.into(),
            ..good.clone()
        });
        let error = doc.validate().expect_err(path);
        assert!(matches!(error, LevelError::Asset(_)), "{path:?}: {error}");
    }
    for (sha256, bytes) in [
        ("0".repeat(63), 1),
        ("A".repeat(64), 1),
        ("0".repeat(64), AssetKind::Script.max_bytes() + 1),
    ] {
        let doc = with_asset(Asset {
            sha256,
            bytes,
            ..good.clone()
        });
        assert!(doc.validate().is_err());
    }
    // Two names for one file would be one file on Windows and two on Linux.
    let mut doc = with_asset(good.clone());
    let twin = Asset {
        path: "Scripts/A.luau".into(),
        ..good
    };
    doc.assets.insert("twin".into(), twin);
    assert!(
        doc.validate()
            .unwrap_err()
            .to_string()
            .contains("same file")
    );
}

#[cfg(unix)]
#[test]
fn links_may_not_lead_out_of_the_project() {
    use std::os::unix::fs::symlink;
    let project = Project::new("links");
    project.write("real/a.luau", b"return 1");
    fs::write(project.0.join("secret.luau"), b"return 1").unwrap();
    let make = |path: &str| {
        with_asset(Asset {
            kind: AssetKind::Script,
            path: path.into(),
            sha256: sha256_hex(b"return 1"),
            bytes: 8,
        })
    };
    symlink("../secret.luau", project.root().join("file.luau")).unwrap();
    symlink("..", project.root().join("folder")).unwrap();
    symlink("real", project.root().join("inside")).unwrap();
    for path in ["file.luau", "folder/secret.luau"] {
        assert!(only_problem(&make(path), &project).contains("escapes"));
        assert!(Asset::from_file(&project.root(), AssetKind::Script, path).is_err());
    }
    assert!(
        make("inside/a.luau")
            .verify_assets(&project.root())
            .is_empty()
    );
}

fn glb(json: &str) -> Vec<u8> {
    let mut json = json.as_bytes().to_vec();
    json.resize(json.len().next_multiple_of(4), b' ');
    let mut out = b"glTF".to_vec();
    out.extend(2_u32.to_le_bytes());
    out.extend((20 + json.len() as u32).to_le_bytes());
    out.extend((json.len() as u32).to_le_bytes());
    out.extend(b"JSON");
    out.extend(json);
    out
}

#[test]
fn models_must_list_the_files_they_point_to() {
    let project = Project::new("gltf");
    let gltf = br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"box%201.bin","byteLength":4}],
        "images":[{"uri":"../textures/box.png"},{"uri":"data:image/png;base64,AA=="},{"bufferView":0}]}"#;
    project.write("models/box.gltf", gltf);
    project.write("models/box 1.bin", b"1234");
    project.write("textures/box.png", b"png");
    let root = project.root();
    let mut doc = with_asset(Asset::from_file(&root, AssetKind::Model, "models/box.gltf").unwrap());
    assert!(only_problem(&doc, &project).contains("needs `models/box 1.bin`"));
    let buffer = Asset::from_file(&root, AssetKind::Data, "models/box 1.bin").unwrap();
    doc.assets.insert("buffer".into(), buffer);
    assert!(only_problem(&doc, &project).contains("needs `textures/box.png`"));
    let image = Asset::from_file(&root, AssetKind::Texture, "textures/box.png").unwrap();
    doc.assets.insert("image".into(), image);
    assert!(doc.verify_assets(&root).is_empty());

    for (data, reason) in [
        (glb(r#"{"asset":{"version":"2.0"}}"#), ""),
        (
            glb(r#"{"images":[{"uri":"../../x.png"}]}"#),
            "outside the project",
        ),
        (
            glb(r#"{"images":[{"uri":"file:///x.png"}]}"#),
            "outside the project",
        ),
        (glb(r#"{"images":"#), "broken"),
        (b"glTF".to_vec(), "not a glTF 2 binary"),
        (Vec::new(), "not a glTF 2 binary"),
    ] {
        project.write("models/a.glb", &data);
        let doc = with_asset(Asset::from_file(&root, AssetKind::Model, "models/a.glb").unwrap());
        if reason.is_empty() {
            assert!(doc.verify_assets(&root).is_empty());
        } else {
            assert!(only_problem(&doc, &project).contains(reason));
        }
    }
}

#[test]
fn saving_replaces_the_file_and_leaves_nothing_behind() {
    let project = Project::new("save");
    let path = project.root().join("levels/one.bslevel");
    let mut doc = LevelDocument::from_text(&sample()).unwrap();
    doc.save_to_path(&path).unwrap();
    doc.name = "second".into();
    doc.save_to_path(&path).unwrap();
    assert_eq!(LevelDocument::load_from_path(&path).unwrap(), doc);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    fs::write(&path, [0xff, 0xfe]).unwrap();
    assert!(matches!(
        LevelDocument::load_from_path(&path),
        Err(LevelError::Io(_))
    ));
}

#[test]
fn only_the_sky_can_be_an_hdr_file() {
    let start = format!(
        "BSLEVEL 2\nlevel \"a\"\nasset noon texture \"noon.hdr\"\nsha256 {}\nbytes 1\n",
        "0".repeat(64)
    );
    let level = LevelDocument::from_text(&format!("{start}world\nsky-texture noon\n")).unwrap();
    assert_eq!(level.world.sky.texture.as_deref(), Some("noon"));
    for tail in ["texture noon", "normal noon"] {
        let error = LevelDocument::from_text(&format!("{start}terrain\nlayer a {tail}\n"));
        let error = error.unwrap_err().to_string();
        let reason = "terrain layer `a` uses `noon.hdr`, but only the sky can be an .hdr file";
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn a_finish_and_a_lens_keep_to_what_there_is() {
    let start = format!(
        "BSLEVEL 2\nlevel \"a\"\nasset night color-table \"night.cube\"\nsha256 {0}\nbytes 1\n\
         asset noon texture \"noon.png\"\nsha256 {0}\nbytes 1\n",
        "0".repeat(64)
    );
    let world = |line: &str| LevelDocument::from_text(&format!("{start}world\n{line}\n"));
    let level = world("finish colors night bright 1 0.5 8").unwrap();
    assert_eq!(level.world.color_table.as_deref(), Some("night"));
    assert_eq!(level.world.finish.bright, [1.0, 0.5, 8.0]);
    assert!(level.used_assets().contains("night"));
    let camera =
        |line: &str| LevelDocument::from_text(&format!("{start}entity 1 \"Eye\"\ncamera {line}\n"));
    assert!(camera("focus 3 stop 0.7 blades 12").is_ok());
    for (error, reason) in [
        (
            world("finish shutter 1.5"),
            "the shutter of a finish is from 0 to 1",
        ),
        (
            world("finish warmth -2"),
            "the warmth of a finish is from -1 to 1",
        ),
        (
            world("finish dark 1 9 1"),
            "the dark parts of a finish have a colour from 0 to 8",
        ),
        (world("finish colors noon"), "noon"),
        (camera("focus 0"), "camera focuses at a distance above 0"),
        (camera("stop 0.5"), "camera has a stop from 0.7 to 64"),
        (camera("blades 13"), "at most 12 blades"),
    ] {
        let error = error.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn broken_levels_are_refused_with_the_line_or_the_reason() {
    let zero = "0".repeat(64);
    let start = format!(
        "BSLEVEL 2\nlevel \"a\"\nasset s script \"s.luau\"\nsha256 {zero}\nbytes 1\n\
         asset m model \"m.glb\"\nsha256 {zero}\nbytes 1\n\
         prefab p\nnode 1 \"root\"\nscript s\nnode 2 \"child\"\nparent 1\n"
    );
    LevelDocument::from_text(&start).unwrap();
    for (tail, reason) in [
        (
            "entity 1 \"a\"\nposition 1 2",
            "line 15: a position is missing",
        ),
        ("entity 1 \"a\"\nposition 1 2 x", "a position cannot be `x`"),
        ("entity 1 \"a\"\nposition 1 2 nan", "non-finite"),
        (
            "entity 1 \"a\"\nposition 1 2 3 4",
            "`4` was not expected here",
        ),
        (
            "entity 1 \"a\"\nposition 0 0 0\nposition 0 0 0",
            "`position` is given twice",
        ),
        (
            "entity 1 \"a\"\nrotation 0 0 0 1\nrotation-degrees 0 0 0",
            "given twice",
        ),
        ("entity 1 \"a\"\nrotation 0 0 0 2", "not a unit quaternion"),
        ("entity 1 \"a\"\nscale 1 0 1", "must not be zero"),
        ("entity 1 \"a\"\nfly 1", "line 15: `fly` is not known here"),
        ("entity 1 a", "must be in quotes"),
        ("entity 1 \"a", "a quote is not closed"),
        ("entity 1 \"a\\q\"", "not valid text"),
        ("entity 1 \"\"", "1 to 128"),
        ("entity 0 \"a\"", "entity id 0"),
        ("entity 4294967296 \"a\"", "outside 1 to"),
        ("entity 1 \"a\"\nentity 1 \"b\"", "entity 1 is given twice"),
        ("entity 1 \"a\"\nparent 2", "does not exist"),
        (
            "entity 1 \"a\"\nparent 2\nentity 2 \"b\"\nparent 1",
            "parent loop",
        ),
        ("entity 1 \"a\"\nlayer x", "does not list"),
        ("world\nlayer x\nlayer x off", "layer `x` is given twice"),
        ("world\nparts 4", "at least 8 m wide"),
        ("world\nparts 64 reach 4000", "32 times"),
        ("world\nparts 64 reach 200 far 100", "further than"),
        ("entity 1 \"a\"\nmodel m2", "not listed"),
        (
            "entity 1 \"a\"\nmodel s",
            "needs a model, but asset `s` is a script",
        ),
        (
            "entity 1 \"a\"\nmodel m material s",
            "needs a material, but asset `s` is a script",
        ),
        (
            "entity 1 \"a\"\nmodel m material a material b",
            "two materials for the same part",
        ),
        (
            "entity 1 \"a\"\nmodel m material a on b",
            "must be in quotes",
        ),
        ("entity 1 \"a\"\ncollider mesh m dynamic 1", "dynamic mesh"),
        (
            "entity 1 \"a\"\ncollider box 1 1 1 character 70",
            "needs a capsule",
        ),
        ("entity 1 \"a\"\ncollider capsule 1 3 character 0", "mass"),
        (
            "entity 1 \"a\"\ncollider capsule 1 1 static",
            "at least twice the radius",
        ),
        (
            "entity 1 \"a\"\ncollider box 1 1 -1 static",
            "greater than zero",
        ),
        ("entity 1 \"a\"\nlight spot 5 50 40", "inner angle"),
        ("entity 1 \"a\"\ncamera near 2 far 1", "near < far"),
        ("entity 1 \"a\"\nparam x number 1", "needs a `script` line"),
        (
            "entity 1 \"a\"\nscript s\nparam x number 1\nparam x number 1",
            "`x` is given twice",
        ),
        ("entity 1 \"a\"\nproperty x int 1", "`int` is not a type"),
        ("entity 1 \"a\"\nproperty x entity 5", "does not exist"),
        (
            "entity 1 \"a\"\nproperty 1x bool true",
            "must be 1 to 64 letters",
        ),
        ("entity 1 \"a\"\ntags a a", "tag `a` is given twice"),
        ("entity 1 \"a\"\ncopy-of q", "not a prefab"),
        (
            "entity 1 \"a\"\ncopy-of p\nmodel m",
            "write `override <node> model ...`",
        ),
        ("entity 1 \"a\"\nmodel m\ncopy-of p", "must come before"),
        (
            "entity 1 \"a\"\ncopy-of p\noverride 3 model m",
            "no such node",
        ),
        (
            "entity 1 \"a\"\ncopy-of p\noverride 1 position 1 1 1",
            "move the root",
        ),
        (
            "entity 1 \"a\"\ncopy-of p\noverride 2 param x bool true",
            "there is no script",
        ),
        (
            "entity 1 \"a\"\ncopy-of p\noverride 2 parent 1",
            "cannot be overridden",
        ),
        ("prefab p", "prefab `p` is given twice"),
        ("prefab q", "exactly one node without a parent"),
        (
            "prefab q\nnode 1 \"a\"\nposition 1 0 0",
            "cannot have a transform",
        ),
        (
            "prefab q\nnode 1 \"a\"\nproperty x entity 2",
            "does not exist",
        ),
        (
            "node 3 \"late\"\nentity 1 \"a\"\nnode 4 \"b\"",
            "only possible inside a prefab",
        ),
        ("terrain\nheights 2 2\nrow 0 1 2", "1 of its 2 height rows"),
        ("terrain\nheights 2 2\nrow 1 1 2", "out of order"),
        ("terrain\nheights 9999 9999", "columns and rows"),
        ("terrain\nterrain", "terrain is given twice"),
        ("terrain\nmix 2 2", "needs a `layer`"),
        ("terrain\nmix-row 0 ff", "needs a `mix`"),
        ("terrain\nlayer a\nlayer a", "given twice"),
        ("terrain\nlayer a tile 0", "tile"),
        ("terrain\nlayer a roughness 2", "0 to 1"),
        ("terrain\nlayer a texture none", "not listed"),
        ("terrain\nlayer a\nmix 1 2", "columns and rows"),
        ("terrain\nlayer a\nmix 2 2\nlayer b", "above `mix`"),
        (
            "terrain\nlayer a\nmix 2 2\nmix-row 0 ffff",
            "1 of its 2 mix rows",
        ),
        ("terrain\nlayer a\nmix 2 2\nmix-row 1 ffff", "out of order"),
        (
            "terrain\nlayer a\nmix 2 2\nmix-row 0 fff",
            "4 hexadecimal digits",
        ),
        (
            "terrain\nlayer a\nmix 2 2\nmix-row 0 ffxf",
            "4 hexadecimal digits",
        ),
        (
            "terrain\nlayer a\nmix 2 2\nmix-row 0 ffff\nmix-row 1 fffe",
            "add up to 255",
        ),
        (
            "terrain\nlayer a\nlayer b\nlayer c\nlayer d\nlayer e\nlayer f\nlayer g\nlayer h\nlayer i",
            "at most 8",
        ),
        ("world\nsize 1 1 0", "greater than zero"),
        ("world\nsun 0 0 0", "must not be zero"),
        ("asset s script \"t.luau\"", "asset `s` is given twice"),
        ("asset t music \"t.ogg\"", "no asset kind"),
        ("level \"b\"", "`level` is given twice"),
    ] {
        let error = LevelDocument::from_text(&format!("{start}{tail}\n")).expect_err(tail);
        assert!(error.to_string().contains(reason), "{tail:?}: {error}");
    }
    for (text, reason) in [
        ("", "empty"),
        ("BSLEVEL 3\n", "unsupported level version: 3"),
        ("hello", "invalid level header"),
        ("BSLEVEL 2\n", "line is missing"),
        ("BSLEVEL 2\nsize 1", "does not start a block"),
    ] {
        let error = LevelDocument::from_text(text).unwrap_err();
        assert!(error.to_string().contains(reason), "{text:?}: {error}");
    }
}

#[test]
fn words_in_the_wrong_order_are_told_the_right_one() {
    let read = |lines: &str| {
        let text = format!("BSLEVEL 2\nlevel \"a\"\n{lines}\n");
        LevelDocument::from_text(&text)
    };
    let light = "the order in this line is `color`, `intensity`, `size`, `shadows`";
    let wheel = "the order in this line is `radius`, `travel`, `hertz`, `damping`, `steered`, `driven`, `braked`";
    for (line, reason) in [
        (
            "light point 3 intensity 2 color 1 1 1",
            format!("line 4: `color` comes too late; {light}"),
        ),
        (
            "light point 3 shadows intensity 2",
            format!("line 4: `intensity` comes too late; {light}"),
        ),
        (
            "wheel driven radius 0.4",
            format!("line 4: `radius` comes too late; {wheel}"),
        ),
        (
            "collider box 1 1 1 static offset 0 1 0 friction 1",
            "`friction` comes too late; the order in this line is `friction`, `bounce`, `offset`"
                .to_owned(),
        ),
        (
            "camera active fov 50",
            "the order in this line is `fov`, `near`, `far`, `focus`, `stop`, `blades`, `active`".to_owned(),
        ),
        (
            "joint hinge at 0 1 0 of 2 axis 0 1 0",
            "`axis` is expected here, not `of`".to_owned(),
        ),
        (
            "joint hinge axis 0 1 0 motor 1 5 limits 0 90",
            "`of`, `to`, `at`, `axis`, `limits`, `motor` or `spring`, `break`, `break-torque`, `touch`"
                .to_owned(),
        ),
        // Not a matter of order.
        (
            "light point 3 color 1 1 1 color 1 0 0",
            "`color` is given twice".to_owned(),
        ),
        (
            "joint slider axis 0 1 0 motor 1 5 spring 0 2 1",
            "a line has either `motor` or `spring`, not both".to_owned(),
        ),
        (
            "light point 3 colour 1 1 1",
            "`colour` was not expected here; this line can have `color`, `intensity`, `size`, `shadows`, in this order"
                .to_owned(),
        ),
    ] {
        let error = read(&format!("entity 1 \"a\"\n{line}")).unwrap_err().to_string();
        assert!(error.contains(&reason), "{line}: {error}");
    }
    for (line, reason) in [
        (
            "world\nsun 0 -1 0 shadows intensity 3",
            "`intensity` comes too late; the order in this line is `color`, `intensity`, `shadows`",
        ),
        (
            "world\nnavigation big radius 1 climb 0.3 height 2 slope 45",
            "`height` is expected here, not `climb`",
        ),
        (
            "terrain\nlayer grass color 1 1 1 tile 4",
            "`tile` comes too late; the order in this line is `tile`, `color`, `roughness`, `texture`, `normal`",
        ),
    ] {
        let error = read(line).unwrap_err().to_string();
        assert!(error.contains(reason), "{line}: {error}");
    }
}

fn pick<'a, T>(rng: &mut Rng, items: &'a [T]) -> &'a T {
    &items[rng.gen_range_usize(items.len())]
}

/// Damaged files must give an error or a level that saves and loads again, never a crash.
#[test]
fn random_damage_never_crashes_the_reader() {
    let clean = sample();
    let words = [
        "entity",
        "node",
        "prefab",
        "copy-of",
        "override",
        "1",
        "-1",
        "0",
        "1e39",
        "-0",
        "inf",
        "18446744073709551615",
        "\"",
        "\\",
        "#",
        "\0",
        "\r",
        "ä",
        "param",
        "world",
        "terrain",
        "heights",
        "row",
        "tags",
        "without",
        "script",
        "collider",
        "box",
        "asset",
        "level",
        " ",
    ];
    let mut rng = Rng::from_seed(0x4c45_5645_4c32);
    let mut accepted = 0;
    for _ in 0..4_000 {
        let mut lines: Vec<String> = clean.lines().map(str::to_owned).collect();
        for _ in 0..=rng.gen_range_usize(3) {
            if lines.len() < 2 {
                break;
            }
            let at = 1 + rng.gen_range_usize(lines.len() - 1);
            match rng.gen_range_usize(6) {
                0 => {
                    lines.remove(at);
                }
                1 => {
                    let copy = pick(&mut rng, &lines).clone();
                    lines.insert(at, copy);
                }
                2 => {
                    let other = rng.gen_range_usize(lines.len());
                    lines.swap(at, other);
                }
                3 => {
                    let mut tokens: Vec<&str> = lines[at].split(' ').collect();
                    let spot = rng.gen_range_usize(tokens.len());
                    tokens[spot] = pick(&mut rng, &words);
                    lines[at] = tokens.join(" ");
                }
                4 => {
                    let mut bytes = lines[at].clone().into_bytes();
                    if !bytes.is_empty() {
                        let spot = rng.gen_range_usize(bytes.len());
                        bytes[spot] = rng.next_u64() as u8;
                    }
                    lines[at] = String::from_utf8_lossy(&bytes).into_owned();
                }
                _ => lines.truncate(at + 1),
            }
        }
        if let Ok(doc) = LevelDocument::from_text(&lines.join("\n")) {
            accepted += 1;
            let text = doc.to_text().expect("an accepted level can be saved");
            assert_eq!(LevelDocument::from_text(&text).as_ref(), Ok(&doc));
            assert_eq!(
                LevelDocument::from_text(&text).unwrap().to_text().unwrap(),
                text
            );
            doc.resolve().expect("an accepted level unfolds");
        }
    }
    assert!(
        accepted > 100,
        "only {accepted} damaged files were still valid"
    );
}

#[test]
fn random_levels_round_trip_exactly() {
    let mut rng = Rng::from_seed(7);
    let float = |rng: &mut Rng| loop {
        let value = f32::from_bits(rng.next_u64() as u32);
        if value.is_finite() {
            return value;
        }
    };
    for _ in 0..300 {
        let mut doc = LevelDocument::new("random");
        doc.world.gravity = [float(&mut rng), float(&mut rng), float(&mut rng)];
        if rng.next_u64() & 1 == 0 {
            doc.world.parts = Some(Parts::new(8.0 + (float(&mut rng).abs() % 1e6)));
        }
        doc.world.remember = rng.next_u64() & 1 == 0;
        for _ in 0..rng.gen_range_usize(20) {
            let id = 1 + rng.next_u64() % MAX_AUTHORED_ENTITY_ID;
            let mut components = Components::default();
            let text: String = (0..rng.gen_range_usize(12))
                .filter_map(|_| char::from_u32(rng.next_u64() as u32 % 0x3000))
                .collect();
            let number = loop {
                let value = f64::from_bits(rng.next_u64());
                if value.is_finite() {
                    break value;
                }
            };
            components.properties = BTreeMap::from([
                ("t".to_owned(), Value::Text(text)),
                ("n".to_owned(), Value::Number(number)),
                ("b".to_owned(), Value::Bool(rng.next_u64() & 1 == 0)),
                ("e".to_owned(), Value::Entity(id)),
                (
                    "v".to_owned(),
                    Value::Vec3([float(&mut rng), 0.0, float(&mut rng)]),
                ),
            ]);
            let mut entity = Entity::new(format!("entity {id}"), components).at([
                float(&mut rng),
                float(&mut rng),
                float(&mut rng),
            ]);
            entity.parent = doc.entities.keys().next().copied();
            if entity.parent != Some(id) {
                // Inserting a smaller first id later cannot close a loop: parents only point at
                // entities that already exist.
                doc.entities.entry(id).or_insert(entity);
            }
        }
        if doc.validate().is_ok() {
            let text = doc.to_text().unwrap();
            assert_eq!(LevelDocument::from_text(&text).unwrap(), doc, "{text}");
        }
    }
}

#[test]
fn a_model_wears_materials_on_all_of_it_or_by_their_names() {
    let zero = "0".repeat(64);
    let asset = |name: &str, kind: &str, path: &str| {
        format!("asset {name} {kind} \"{path}\"\n  sha256 {zero}\n  bytes 1\n\n")
    };
    let text = format!(
        "BSLEVEL 2\n\nlevel \"Gate\"\n\n{}{}{}entity 1 \"Gate\"\n  model gate animation \"Turn\" \
         material rust material wet on \"Old \\\"Iron\\\"\"\n",
        asset("gate", "model", "gate.glb"),
        asset("rust", "material", "rust.bsmat"),
        asset("wet", "material", "wet.bsmat"),
    );
    let level = LevelDocument::from_text(&text).unwrap();
    let Content::Own(own) = &level.entities[&1].content else {
        panic!("it has components of its own");
    };
    let model = own.model.clone().unwrap();
    let of = |part: &str| model.materials.get(part).map(String::as_str);
    assert_eq!(
        [of(""), of("Old \"Iron\""), of("Wood")],
        [Some("rust"), Some("wet"), None]
    );
    let written = level.to_text().unwrap();
    assert_eq!(LevelDocument::from_text(&written).unwrap(), level);
    assert!(written.contains("material rust material wet on \"Old"));
}

#[test]
fn sound_bank_events_and_reverb_zones_round_trip_and_validate() {
    let text = format!(
        r#"BSLEVEL 2

level "Audio Hall"

asset main sound-bank "audio/main.bsbank"
  sha256 {h}
  bytes 128

asset hum sound "audio/hum.wav"
  sha256 {h}
  bytes 44

entity 1 "Explicit event"
  sound main event "torch" volume 0.8 pitch 1.1 range 15 loop autoplay

entity 2 "Bare event"
  sound footsteps volume 1 pitch 1 range 12

entity 3 "Plain sound"
  sound hum volume 0.5 pitch 1 range 0 loop autoplay

entity 4 "Cave"
  reverb sphere 12 decay 3.2 damping 0.3 wet 0.45 send 0.6 fade 2.5 priority 2

entity 5 "Hall"
  reverb box 10 4 14 decay 1.8 damping 0.4 wet 0.3 send 0.4 fade 1 priority 1
"#,
        h = "a".repeat(64)
    );
    let doc = LevelDocument::from_text(&text).unwrap();
    let written = doc.to_text().unwrap();
    let again = LevelDocument::from_text(&written).unwrap();
    assert_eq!(doc, again);
    assert_eq!(doc.assets["main"].kind, AssetKind::SoundBank);

    // Without any sound-bank asset, a bare missing sound name is still refused.
    let no_bank =
        "BSLEVEL 2\nlevel \"No bank\"\nentity 1 \"X\"\n  sound missing volume 1 pitch 1 range 5\n";
    assert!(LevelDocument::from_text(no_bank).is_err());

    // Reverb with out-of-range damping (> 1) is refused.
    let bad_reverb = "BSLEVEL 2\nlevel \"Bad\"\nentity 1 \"X\"\n  reverb sphere 5 damping 1.5\n";
    assert!(LevelDocument::from_text(bad_reverb).is_err());
}

#[test]
fn a_copy_of_a_prefab_can_have_every_kind_of_part_or_lose_it() {
    let full = Components {
        // What breaks falls as its material says, see `drives`.
        falling: None,
        model: Some(Model {
            materials: [("".into(), "rust.bsmat".into())].into(),
            ..Model::new("door.glb")
        }),
        // A walker needs a collider that it or its own speed moves, and that fits its size.
        collider: Some(Collider::new(
            Shape::Capsule {
                radius: 0.3,
                height: 1.8,
            },
            Body::Kinematic,
        )),
        // What breaks cannot walk, so it has its turn below.
        breakable: None,
        light: Some(Light {
            kind: LightKind::Point { range: 3.0 },
            color: [1.0; 3],
            intensity: 1.0,
            size: Light::SIZE,
            shadows: false,
        }),
        effect: Some(Effect::new("fire.bsfx")),
        decal: Some(Decal::new("stain.bsdecal")),
        sound: Some(Sound {
            asset: "wind.wav".into(),
            event: None,
            volume: 1.0,
            pitch: 1.0,
            range: 20.0,
            looping: false,
            autoplay: false,
        }),
        reverb: Some(ReverbZone::default()),
        finish: Some(FinishZone {
            shape: ZoneShape::Sphere { radius: 3.0 },
            priority: 2,
            fade: 0.5,
            finish: Finish {
                warmth: 0.5,
                dark: [0.5, 1.0, 2.0],
                ..Finish::default()
            },
        }),
        camera: Some(Camera {
            fov: 60.0,
            near: 0.1,
            far: 100.0,
            ..Camera::default()
        }),
        walker: Some(Walker::new(2.0)),
        nav_link: Some(NavLink {
            end: [1.0, 0.0, 0.0],
            one_way: false,
            area: None,
            cost: 0.0,
        }),
        nav_volume: Some(NavVolume {
            size: [2.0; 3],
            area: None,
        }),
        joint: Some(Joint::new(JointKind::Fixed)),
        // What drives does not walk.
        vehicle: None,
        wheel: None,
        ragdoll: None,
        parent_joint: None,
        grips: Some([("hand.r".to_owned(), Grip::default())].into()),
        sequence: Some(Sequence {
            start: true,
            roles: [("Guard".to_owned(), 1)].into(),
            ..Sequence::new("intro.bsseq")
        }),
        path: Some(Path {
            closed: true,
            points: [[0.0; 3], [5.0, 0.0, 0.0], [5.0, 0.0, 5.0]]
                .map(PathPoint::new)
                .into(),
            road: Some(Road::new(Lies::Follow)),
            rows: vec![PathRow::new(InRow::Model("door.glb".into()), 2.0)],
            ..Path::default()
        }),
        rides: Some(Rides::new(1, 3.0)),
        water: Some(Water::new(WaterKind::River { bed: None })),
        spawn: Some("player".into()),
        mind: Some("guard.bsmind".into()),
        senses: Some(Senses::default()),
        script: Some(Script {
            asset: "door.luau".into(),
            params: BTreeMap::new(),
        }),
        hidden: true,
        tags: ["one".to_owned()].into(),
        properties: [("speed".to_owned(), Value::Number(5.0))].into(),
    };
    let breaks = Components {
        model: full.model.clone(),
        collider: Some(Collider::new(Shape::Box([1.0; 3]), Body::Static)),
        breakable: Some(Breakable {
            held: Held::Bottom,
            dust: Some("fire.bsfx".into()),
            sound: Some("wind.wav".into()),
            ..Breakable::new(BreakPattern::Chunks(9))
        }),
        ..Components::default()
    };
    let drives = Components {
        collider: Some(Collider::new(
            Shape::Box([1.0; 3]),
            Body::Dynamic { mass: 9.0 },
        )),
        falling: Some(Falling {
            gravity: 0.5,
            hold: [true, false, false],
            ..Falling::default()
        }),
        vehicle: Some(Vehicle::default()),
        ..Components::default()
    };
    for (original, wanted) in [
        (Components::default(), full.clone()),
        (Components::default(), drives.clone()),
        (drives, full.clone()),
        (Components::default(), breaks.clone()),
        (breaks, full.clone()),
        (full, Components::default()),
    ] {
        let mut level = LevelDocument::new("Copies");
        level.world.navigation = vec![NavSize {
            name: None,
            radius: 0.4,
            height: 1.8,
            climb: 0.35,
            slope: 50.0,
            cell: None,
        }];
        for (kind, path) in [
            (AssetKind::Model, "door.glb"),
            (AssetKind::Effect, "fire.bsfx"),
            (AssetKind::Decal, "stain.bsdecal"),
            (AssetKind::Material, "rust.bsmat"),
            (AssetKind::Mind, "guard.bsmind"),
            (AssetKind::Sequence, "intro.bsseq"),
            (AssetKind::Sound, "wind.wav"),
            (AssetKind::Script, "door.luau"),
        ] {
            let asset = Asset {
                kind,
                path: path.into(),
                sha256: "0".repeat(64),
                bytes: 1,
            };
            level.assets.insert(path.into(), asset);
        }
        let root = PrefabNode {
            name: "Root".into(),
            parent: None,
            transform: Transform::IDENTITY,
            components: original.clone().into(),
        };
        let prefab = Prefab {
            nodes: [(1, root)].into(),
        };
        level.prefabs.insert("thing".into(), prefab);
        let mut change = Override::default();
        change.turn_into(&original, &wanted);
        let copy = Entity {
            content: Content::Instance(PrefabInstance {
                prefab: "thing".into(),
                overrides: [(1, change)].into(),
            }),
            ..Entity::new("Copy", Components::default())
        };
        level.entities.insert(1, copy);
        assert_eq!(*level.resolve().unwrap()[0].components, wanted);
    }
}

#[test]
fn what_is_the_same_is_there_once() {
    let text = "BSLEVEL 2\nlevel \"Street\"\nworld\n\
        prefab pair\n\
        node 1 \"Foot\"\n  light point 4 intensity 2\n\
        node 2 \"Head\"\n  parent 1\n  property foot entity 1\n\
        entity 1 \"A\"\n  position 1 0 0\n  tags old\n\
        entity 2 \"B\"\n  position 2 0 0\n  tags old\n\
        entity 3 \"C\"\n  tags new\n\
        entity 4 \"D\"\n  copy-of pair\n\
        entity 5 \"E\"\n  copy-of pair\n  override 1 tags lit\n";
    let mut level = LevelDocument::from_text(text).unwrap();
    let parts = |level: &LevelDocument, id| {
        let all = level.resolve().unwrap();
        let found = all.into_iter().find(|entity| entity.id == id);
        found.unwrap().components
    };
    let [a, b, c] = [1, 2, 3].map(|id| parts(&level, id));
    assert!(Arc::ptr_eq(&a, &b));
    assert_ne!(a, c);
    let foot = &level.prefabs["pair"].nodes[&1].components;
    assert!(Arc::ptr_eq(foot, &parts(&level, 4)));
    // One that is changed, or that names something of its own copy, is another one.
    assert!(!Arc::ptr_eq(foot, &parts(&level, 5)));
    let target = |copy| {
        let head = parts(&level, prefab_child_id(copy, 2));
        head.properties["foot"].clone()
    };
    assert_eq!(target(4), Value::Entity(4));
    assert_eq!(target(5), Value::Entity(5));
    // Changing one leaves the other as it is.
    let Content::Own(own) = &mut level.entities.get_mut(&1).unwrap().content else {
        unreachable!()
    };
    Arc::make_mut(own).tags.clear();
    assert!(parts(&level, 1).tags.is_empty());
    assert_eq!(parts(&level, 2), b);
}
