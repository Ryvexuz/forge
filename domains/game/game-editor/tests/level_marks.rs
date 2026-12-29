//! What the editor draws over a level has to agree with the game.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use foundation::quat::Quat;
use foundation::rng::Rng;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{
    Icon, LevelEditor, LineMark, MarkOptions, Marks, ModelShapes, Role, Shapes as _,
};
use game_editor::session::Session;
use game_runtime::world::GameOptions;
use game_script::{GameHost as _, Ray};
use live_link::level_document::{
    Asset, AssetKind, Body, Camera, Collider, Components, Entity, LevelDocument, Light, LightKind,
    Model, Ragdoll, Shape, Sound,
};
use viewport_tools::{Lens, View};

const ALL: MarkOptions = MarkOptions {
    all_colliders: true,
    aspect: 1.5,
};

fn marks(editor: &LevelEditor) -> Marks {
    editor.marks(&ModelShapes::default(), ALL)
}

fn points(mark: &LineMark) -> impl Iterator<Item = DVec3> {
    mark.lines.iter().flatten().copied()
}

fn of(marks: &Marks, id: u64, role: Role) -> Option<&LineMark> {
    (marks.lines.iter()).find(|mark| mark.id == id && mark.role == role)
}

fn turned(rng: &mut Rng) -> Quat {
    let mut part = || rng.next_f32_unit() * 2.0 - 1.0;
    let axis = Vec3::new(part(), part(), part() + 1.5).normalize();
    Quat::from_axis_angle(axis, part() * 3.0)
}

/// Shapes of every kind, stretched, mirrored and below stretched parents.
/// Physics is asked where their surfaces are.
#[test]
fn collision_shapes_are_drawn_where_the_game_has_them() {
    let folder = std::env::temp_dir().join(format!("forge-marks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let mut rng = Rng::from_seed(7);
    let mut level = LevelDocument::new("marks");
    let shapes = [
        Shape::Box([1.0, 2.0, 0.5]),
        Shape::Sphere { radius: 0.6 },
        Shape::Capsule {
            radius: 0.3,
            height: 1.8,
        },
    ];
    let bodies = [
        Body::Static,
        Body::Dynamic { mass: 2.0 },
        Body::Kinematic,
        Body::Character { mass: 70.0 },
    ];
    let mut id = 0;
    for shape in &shapes {
        for body in bodies {
            let character = matches!(body, Body::Character { .. });
            if character && !matches!(shape, Shape::Capsule { .. }) {
                continue;
            }
            for turn in 0..4 {
                let mut size = || 0.6 + rng.next_f32_unit();
                let mut scale = Vec3::new(size(), size() + 0.9, size());
                if turn == 3 {
                    scale.x = -scale.x;
                }
                let mut entity = Entity::new(format!("thing {id}"), Components::default());
                entity.transform = Transform {
                    translation: Vec3::new(id as f32 * 20.0, 5.0, 0.0),
                    rotation: turned(&mut rng),
                    scale,
                };
                // Half of them below a parent that stretches as well.
                if turn % 2 == 0 {
                    let above = entity.clone();
                    entity.transform = Transform {
                        translation: Vec3::new(0.4, -0.3, 0.2),
                        rotation: turned(&mut rng),
                        scale: Vec3::new(1.1, 1.4, 0.9),
                    };
                    id += 1;
                    entity.parent = Some(id);
                    level.entities.insert(id, above);
                }
                if let live_link::level_document::Content::Own(parts) = &mut entity.content {
                    let mut collider = Collider::new(shape.clone(), body);
                    collider.offset = [0.2, 0.5, -0.3];
                    std::sync::Arc::make_mut(parts).collider = Some(collider);
                }
                id += 1;
                level.entities.insert(id, entity);
            }
        }
    }
    let mut session = Session::create(&folder.join("levels/marks.bslevel"), level).unwrap();
    let marks = marks(&session.editor);
    assert_eq!(marks.lines.len(), 40);
    let game = session.play(GameOptions::default()).unwrap();
    for mark in &marks.lines {
        assert_eq!(mark.role, Role::Solid);
        let corners: Vec<DVec3> = points(mark).collect();
        let sum = corners.iter().fold(DVec3::ZERO, |sum, &p| sum + p);
        let middle = sum * (1.0 / corners.len() as f64);
        for corner in corners {
            // Every shape is convex, so a ray to its middle meets the outside
            // where the line is drawn.
            let out = (corner - middle).normalize();
            let from = Vec3::from(corner + out);
            let hit = game.world().raycast(Ray {
                origin: from,
                direction: Vec3::from(out * -1.0),
                max_distance: 5.0,
                ignore: None,
            });
            let hit = hit.unwrap_or_else(|| panic!("nothing at {corner:?} of {}", mark.id));
            assert_eq!(hit.entity, mark.id);
            let apart = (hit.distance - 1.0).abs();
            assert!(apart < 3e-3, "{} is off by {apart} at {corner:?}", mark.id);
        }
    }
    drop(game);
    let _ = std::fs::remove_dir_all(&folder);
}

fn parts(fill: impl FnOnce(&mut Components)) -> Components {
    let mut components = Components::default();
    fill(&mut components);
    components
}

fn light(kind: LightKind) -> Components {
    parts(|c| {
        c.light = Some(Light {
            kind,
            color: [1.0; 3],
            intensity: 1.0,
            size: Light::SIZE,
            shadows: false,
        });
    })
}

/// One of each thing that has no surface, all stretched and turned.
fn things() -> LevelEditor {
    let place = Transform {
        translation: Vec3::new(1.0, 2.0, 3.0),
        rotation: Quat::from_axis_angle(Vec3::Y, 0.7),
        scale: Vec3::new(3.0, 0.5, 2.0),
    };
    let sound = |range| {
        parts(|c| {
            c.sound = Some(Sound {
                asset: "hum".into(),
                event: None,
                volume: 1.0,
                pitch: 1.0,
                range,
                looping: true,
                autoplay: true,
            });
        })
    };
    let all = [
        light(LightKind::Directional),
        light(LightKind::Point { range: 4.0 }),
        light(LightKind::Spot {
            range: 10.0,
            inner: 20.0,
            outer: 35.0,
        }),
        parts(|c| {
            c.camera = Some(Camera {
                fov: 50.0,
                near: 0.5,
                far: 30.0,
                active: true,
                ..Camera::default()
            });
        }),
        sound(6.0),
        sound(0.0),
        parts(|c| c.spawn = Some("player".into())),
        parts(|c| c.collider = Some(Collider::new(Shape::Box([1.0; 3]), Body::Sensor))),
        Components::default(),
        parts(|c| c.effect = Some(live_link::level_document::Effect::new("fire"))),
        parts(|c| c.sequence = Some(live_link::level_document::Sequence::new("intro"))),
    ];
    let mut level = LevelDocument::new("things");
    level.assets.insert(
        "hum".into(),
        live_link::level_document::Asset {
            kind: live_link::level_document::AssetKind::Sound,
            path: "sounds/hum.wav".into(),
            bytes: 1,
            sha256: "0".repeat(64),
        },
    );
    level.assets.insert(
        "fire".into(),
        live_link::level_document::Asset {
            kind: live_link::level_document::AssetKind::Effect,
            path: "effects/fire.bsfx".into(),
            bytes: 1,
            sha256: "0".repeat(64),
        },
    );
    level.assets.insert(
        "intro".into(),
        live_link::level_document::Asset {
            kind: live_link::level_document::AssetKind::Sequence,
            path: "scenes/intro.bsseq".into(),
            bytes: 1,
            sha256: "0".repeat(64),
        },
    );
    level.entities = (1..)
        .zip(all)
        .map(|(id, components)| {
            let mut entity = Entity::new(format!("thing {id}"), components);
            entity.transform = place;
            (id, entity)
        })
        .collect::<BTreeMap<u64, Entity>>();
    LevelEditor::new(level).unwrap()
}

#[test]
fn everything_without_a_model_has_an_icon() {
    let mut editor = things();
    let shown = marks(&editor);
    let icons: Vec<Icon> = shown.icons.iter().map(|mark| mark.icon).collect();
    use Icon::*;
    assert_eq!(
        icons,
        [
            Sun, Lamp, Spot, Camera, Sound, Sound, Spawn, Trigger, Empty, Effect, Cutscene
        ]
    );
    assert!(shown.icons.iter().all(|mark| !mark.selected));
    // Only the trigger draws a line while nothing is selected.
    assert_eq!(shown.lines.len(), 1);
    assert_eq!(shown.lines[0].role, Role::Trigger);
    let quiet = editor.marks(&ModelShapes::default(), MarkOptions::default());
    assert_eq!(quiet.lines, []);

    // Objects below a selected one are drawn as well.
    editor
        .edit("Nest", |tx| {
            tx.entity(2)?.parent = Some(9);
            Ok(())
        })
        .unwrap();
    editor.select([9]);
    let shown = editor.marks(&ModelShapes::default(), MarkOptions::default());
    let selected = |mark: &&game_editor::level_edit::IconMark| mark.selected;
    let selected: BTreeSet<u64> = (shown.icons.iter().filter(selected))
        .map(|mark| mark.id)
        .collect();
    assert_eq!(selected, BTreeSet::from([2, 9]));
    assert!(of(&shown, 2, Role::Light).is_some());
}

#[test]
fn ranges_are_metres_whatever_the_size_of_the_object() {
    let mut editor = things();
    editor.select(1..=9);
    let shown = marks(&editor);
    let at = DVec3::new(1.0, 2.0, 3.0);
    let forward = DVec3::from(Quat::from_axis_angle(Vec3::Y, 0.7).rotate_vec(Vec3::Z * -1.0));
    for (id, role, range) in [(2, Role::Light, 4.0), (5, Role::Sound, 6.0)] {
        let mark = of(&shown, id, role).unwrap();
        assert!(points(mark).all(|p| ((p - at).length() - range).abs() < 1e-6));
    }
    assert!(
        of(&shown, 6, Role::Sound).is_none(),
        "a sound without a range is heard everywhere"
    );
    // The ends of the cone are as far as the light goes, at both its angles.
    let spot = of(&shown, 3, Role::Light).unwrap();
    let mut angles = BTreeSet::new();
    for p in points(spot).filter(|p| (*p - at).length() > 1e-6) {
        assert!(((p - at).length() - 10.0).abs() < 1e-5);
        let angle = (p - at).normalize().dot(forward).acos().to_degrees();
        angles.insert(angle.round() as i32);
    }
    assert_eq!(angles, BTreeSet::from([20, 35]));
}

#[test]
fn a_camera_shows_exactly_its_picture() {
    let mut editor = things();
    editor.select([4]);
    let shown = marks(&editor);
    let at = DVec3::new(1.0, 2.0, 3.0);
    let turn = Quat::from_axis_angle(Vec3::Y, 0.7);
    let forward = DVec3::from(turn.rotate_vec(Vec3::Z * -1.0));
    let lens = Lens::Perspective {
        fov_y: 50f64.to_radians(),
    };
    let view = View::look_at(at, at + forward, DVec3::Y, lens, [900.0, 600.0]).unwrap();
    let mut depths = BTreeSet::new();
    for p in points(of(&shown, 4, Role::Camera).unwrap()) {
        let [x, y] = view.project(p).unwrap();
        assert!(x.abs().min((x - 900.0).abs()) < 1e-3, "{x}");
        assert!(y.abs().min((y - 600.0).abs()) < 1e-3, "{y}");
        depths.insert(((p - at).dot(forward) * 100.0).round() as i32);
    }
    assert_eq!(depths, BTreeSet::from([50, 3000]));
}

#[test]
fn models_that_are_not_read_yet_still_show_their_place() {
    let shapes = ModelShapes::default();
    assert!(shapes.model_bounds("chair").is_some());
}

/// The limbs of a figure that is turned, enlarged, and below what falls.
#[test]
fn limbs_are_drawn_where_the_game_hits_them() {
    let folder = std::env::temp_dir().join(format!("forge-limbs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../platform/game-script/examples/key_and_door");
    std::fs::copy(example.join("models/player.glb"), folder.join("guy.glb")).unwrap();
    let mut level = LevelDocument::new("limbs");
    let asset = Asset::from_file(&folder, AssetKind::Model, "guy.glb").unwrap();
    level.assets.insert("guy".to_owned(), asset);
    let ragdoll = parts(|parts| parts.ragdoll = Some(Ragdoll::default()));
    let mut guy = Entity::new("Guy", ragdoll);
    guy.transform.translation = Vec3::new(3.0, 1.0, -2.0);
    guy.transform.rotation = turned(&mut Rng::from_seed(3));
    let model = parts(|parts| parts.model = Some(Model::new("guy")));
    let mut figure = Entity::new("Figure", model);
    figure.parent = Some(1);
    figure.transform.scale = Vec3::new(1.5, 1.5, 1.5);
    figure.transform.translation = Vec3::new(0.0, -0.9, 0.0);
    level.entities.insert(1, guy);
    level.entities.insert(2, figure);
    let mut session = Session::create(&folder.join("limbs.bslevel"), level).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while session.update() || session.loading() > 0 {
        assert!(Instant::now() < end, "the model does not load");
        std::thread::sleep(Duration::from_millis(5));
    }
    let drawn = |session: &Session| {
        let marks = session
            .editor
            .marks(session.shapes(), MarkOptions::default());
        of(&marks, 1, Role::Moving).map(|mark| points(mark).collect::<Vec<_>>())
    };
    assert_eq!(drawn(&session), None);
    session.editor.select([1]);
    let corners = drawn(&session).unwrap();
    assert!(corners.len() > 1000, "{}", corners.len());
    let mut game = session.play(GameOptions::default()).unwrap();
    let limbs = game.world_mut().limp().unwrap();
    for corner in corners {
        // It is on or in one of the limbs, whichever way that surface looks.
        let near = [Vec3::X, Vec3::Y, Vec3::Z].into_iter().any(|way| {
            [way, way * -1.0].into_iter().any(|way| {
                let ray = Ray {
                    origin: Vec3::from(corner) - way * 2e-3,
                    direction: way,
                    max_distance: 4e-3,
                    ignore: None,
                };
                limbs.limb_at(1, ray).unwrap().is_some()
            })
        });
        assert!(near, "nothing at {corner:?}");
    }
    drop(game);
    let _ = std::fs::remove_dir_all(&folder);
}
