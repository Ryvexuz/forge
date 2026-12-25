//! A level shown as a cutscene has it, against the game that plays the same cutscene.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use animation_core::graph_def::GraphDef;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::level_edit::{Button, Keys, Viewport};
use game_editor::session::{Moment, Reads, Session};
use game_runtime::world::{Game, GameOptions, Model};
use game_script::SequenceHost as _;
use live_link::level_document::{Asset, AssetKind};
use sequence::{Sequence, SequenceDef};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Files that the cutscene names, read at once.
struct Files(PathBuf);

impl Reads for Files {
    fn model(&mut self, path: &str) -> Option<Arc<Model>> {
        let bytes = fs::read(self.0.join(path)).ok()?;
        Model::new(bytes, |uri| Err(format!("no {uri}")))
            .ok()
            .map(Arc::new)
    }

    fn graph(&mut self, path: &str) -> Option<Arc<GraphDef>> {
        let text = fs::read_to_string(self.0.join(path)).ok()?;
        GraphDef::from_json(&text).ok().map(Arc::new)
    }
}

const SCENE: &str = "scenes/scene.bsseq";

/// The object with the cutscene is turned and away from the middle, so that whoever mixes up the
/// two spaces is caught.
const OWNER: &str = "entity 1 \"Scene\"\n  position 10 0 3\n  rotation 0 0.38268343 0 0.92387953\n  \
                     sequence scene start\n";

/// A level with a cutscene that starts by itself, and the session on it.
struct Stage {
    session: Session,
    sequence: Arc<Sequence>,
    files: Files,
    _folder: Folder,
}

fn stage(name: &str, scene: &str, roles: &[(&str, u64)], body: &str) -> Stage {
    let to = std::env::temp_dir().join(format!("forge-cutscene-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&to);
    for part in ["levels", "models", "scenes"] {
        fs::create_dir_all(to.join(part)).unwrap();
    }
    let folder = Folder(to.canonicalize().unwrap());
    let root = folder.0.clone();
    let models = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../platform/game-script/examples/key_and_door/models");
    fs::copy(models.join("player.glb"), root.join("models/figure.glb")).unwrap();
    fs::copy(models.join("player.glb"), root.join("models/moves.glb")).unwrap();
    fs::copy(models.join("key.glb"), root.join("models/key.glb")).unwrap();
    let scene = format!("{{\"format\": \"sequence\", \"version\": 1, {scene}}}");
    fs::write(root.join(SCENE), &scene).unwrap();
    let mut text = "BSLEVEL 2\nlevel \"stage\"\n".to_owned();
    for (asset, kind, path) in [
        ("figure", AssetKind::Model, "models/figure.glb"),
        ("key", AssetKind::Model, "models/key.glb"),
        ("moves", AssetKind::Model, "models/moves.glb"),
        ("scene", AssetKind::Sequence, SCENE),
    ] {
        let known = Asset::from_file(&root, kind, path).unwrap();
        text += &format!(
            "asset {asset} {} \"{path}\"\nsha256 {}\nbytes {}\n",
            kind.as_str(),
            known.sha256,
            known.bytes
        );
    }
    // Prefabs come before the objects.
    let (prefabs, body) = body.split_once("---\n").unwrap_or(("", body));
    text += prefabs;
    text += OWNER;
    for (role, id) in roles {
        text += &format!("  role \"{role}\" {id}\n");
    }
    text += body;
    fs::write(root.join("levels/stage.bslevel"), text).unwrap();
    let mut session = Session::open(&root.join("levels/stage.bslevel")).unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    session.update();
    while session.loading() > 0 {
        assert!(Instant::now() < end, "waited too long for the models");
        std::thread::sleep(Duration::from_millis(5));
        session.update();
    }
    assert_eq!(session.problems(), []);
    let def = SequenceDef::from_json(&scene).unwrap();
    let sequence = Sequence::new(def, |name| Err(format!("no {name}"))).unwrap();
    Stage {
        session,
        sequence: Arc::new(sequence),
        files: Files(root),
        _folder: folder,
    }
}

impl Stage {
    fn show(&mut self, time: f64) {
        self.show_led(time, false);
    }

    fn show_led(&mut self, time: f64, leads_all: bool) {
        let moment = Moment {
            file: SCENE,
            sequence: &self.sequence,
            time,
            leads_all,
        };
        self.session.rehearse(Some(moment), &mut self.files);
    }

    fn hide(&mut self) {
        self.session.rehearse(None, &mut self.files);
    }

    fn at(&self, id: u64) -> Transform {
        self.session.editor.stands(id)
    }

    /// Lets the game play, and calls `each` after steps in which the cutscene runs, with the level
    /// shown at the same time.
    fn against_the_game(&mut self, each: impl Fn(&Self, &Game, f64)) {
        let mut game = self.session.play(GameOptions::default()).unwrap();
        let mut seen = 0;
        for number in 0..2000 {
            game.step().unwrap();
            let Some(now) = game.world().sequence(1) else {
                assert!(number < 5 || seen > 0, "the cutscene begins by itself");
                if seen > 0 {
                    break;
                }
                continue;
            };
            seen += 1;
            // Every step would show nothing new.
            if seen % 7 == 0 && now.time < now.length {
                self.show(now.time);
                each(self, &game, now.time);
            }
        }
        assert!(seen > 20, "only {seen} steps");
        assert_eq!(game.take_faults().len(), 0);
    }
}

fn in_game(game: &Game, id: u64) -> Transform {
    let entity = game.world().entities().get(id);
    entity.unwrap().drawn(1.0)
}

#[track_caller]
fn same(a: Transform, b: Transform, most: f32, what: &str) {
    let far = (a.translation - b.translation).length();
    let turned = a.rotation.dot(b.rotation).abs();
    let sized = (a.scale - b.scale).length();
    let good = far < most && turned > 1.0 - most && sized < most;
    assert!(good, "{what}: {a:?} is not {b:?}");
}

#[test]
fn everybody_is_where_the_game_has_them() {
    let roles = r#""length": 2, "roles": [
        { "name": "Lift", "position": [[[0, 0, "linear"], [2, 4]], 3, null],
          "turn": [null, [[0, 0, "linear"], [2, 90]], null] },
        { "name": "Leaf", "turn": [[[0, 0], [1, 40], [2, 10]], null, null],
          "size": [[[0, 1], [2, 2]], null, null] }]"#;
    // One of them is in a group that stands elsewhere and is turned.
    let body = "entity 2 \"Lift\"\n  position 1 1 -7\n  rotation 0 0.70710677 0 0.70710677\n  \
                model key\n\
                entity 3 \"Tree\"\n  position 5 2 0\n  rotation 0 0 0.38268343 0.92387953\n\
                entity 4 \"Leaf\"\n  parent 3\n  position 0 2 1\n  model key\n\
                entity 5 \"Dew\"\n  parent 4\n  position 0.5 0 0\n  model key\n";
    let mut stage = stage("places", roles, &[("Lift", 2), ("Leaf", 4)], body);
    let level = stage.session.editor.level().clone();
    stage.against_the_game(|stage, game, time| {
        for id in 1..=5 {
            let what = format!("{id} at {time}");
            same(stage.at(id), in_game(game, id), 1e-3, &what);
        }
    });
    assert_eq!(
        *stage.session.editor.level(),
        level,
        "the level stays as it is"
    );
    assert!(!stage.session.editor.is_dirty() && !stage.session.editor.undo());
    let shown = stage.at(2);
    stage.hide();
    assert_eq!(stage.at(2).translation, Vec3::new(1.0, 1.0, -7.0));
    assert_ne!(shown.translation, stage.at(2).translation);
}

#[test]
fn what_is_held_goes_with_the_hand_of_a_figure() {
    let roles = r#""length": 3, "roles": [
        { "name": "Guard", "position": [[[0, 0, "linear"], [3, 4]], null, null],
          "clips": [{ "at": 0, "length": 1.5, "clip": "walk", "looping": true },
                    { "at": 1, "length": 2, "clip": "walk", "file": "../models/moves.glb",
                      "looping": true }] },
        { "name": "Sword", "position": [[[0, 0.1], [3, 0.3]], -0.4, null],
          "holds": [{ "at": 0.5, "length": 1, "to": "Guard", "joint": "arm.r" },
                    { "at": 2, "to": "Guard" }] }]"#;
    let body = "entity 2 \"Guard\"\n  position 0 0.9 0\n  model figure animation \"idle\"\n\
                entity 3 \"Sword\"\n  position 5 1 5\n  model key\n";
    let mut stage = stage("holds", roles, &[("Guard", 2), ("Sword", 3)], body);
    stage.against_the_game(|stage, game, time| {
        same(
            stage.at(2),
            in_game(game, 2),
            1e-3,
            &format!("the guard at {time}"),
        );
        // The hand itself goes on for a step before the game takes hold of it.
        let near_edge = [0.5, 1.5, 2.0]
            .iter()
            .any(|edge| (time - edge).abs() < 0.05);
        if !near_edge {
            same(
                stage.at(3),
                in_game(game, 3),
                0.02,
                &format!("the sword at {time}"),
            );
        }
    });
    // Jumping to a time gives the same as going there.
    stage.show(1.0);
    let there = stage.at(3);
    stage.show(2.9);
    stage.show(1.0);
    assert_eq!(stage.at(3), there);
}

#[test]
fn values_and_those_who_are_only_there_for_it_show() {
    let roles = r#""length": 2, "roles": [
        { "name": "Lamp", "values": [
            { "of": "light.intensity", "parts": [[[0, 0, "linear"], [2, 8]]] },
            { "of": "light.color", "parts": [1, 0, [[0, 1, "linear"], [2, 0]]] }] },
        { "name": "Eye", "values": [{ "of": "camera.fov", "parts": [[[0, 60], [2, 30]]] }] },
        { "name": "Crowd", "spawn": "man", "position": [2, 0, [[0, 0, "linear"], [2, 4]]] }]"#;
    let body = "prefab man\n  node 1 \"Body\"\n    model key\n---\n\
                entity 2 \"Lamp\"\n  position 0 3 0\n  light point 9 color 0.5 0.5 0.5 intensity 2\n\
                entity 3 \"Eye\"\n  position 0 3 5\n  camera fov 70 near 0.1 far 100\n";
    let mut stage = stage("values", roles, &[("Lamp", 2), ("Eye", 3)], body);
    let objects = stage.session.editor.objects().count();
    stage.show(1.0);
    let light = stage.session.editor.light(2).unwrap();
    assert!((light.intensity - 4.0).abs() < 1e-3, "{light:?}");
    assert_eq!([light.color[0], light.color[1]], [1.0, 0.0]);
    let fov = stage.session.editor.camera(3).unwrap().fov;
    assert!(fov < 60.0 && fov > 30.0, "{fov}");
    let seen = stage.session.seen_by(3, None).unwrap();
    assert!((seen.fov_y.to_degrees() - fov).abs() < 1e-3);
    // The one that the cutscene makes for itself.
    assert!(stage.session.editor.objects().count() > objects);
    let guest = stage.session.who_plays(SCENE, "Crowd").unwrap();
    let place = stage.session.place_in_scene(SCENE, guest).unwrap();
    assert!(
        (place.translation - Vec3::new(2.0, 0.0, 2.0)).length() < 1e-3,
        "{place:?}"
    );
    let mut viewport = Viewport::default();
    viewport.frame(&stage.session.editor, stage.session.shapes());
    let view = viewport.view().unwrap();
    let count = |stage: &Stage| stage.session.editor.picture(&view).unwrap().models.len();
    assert_eq!(count(&stage), 1, "it is in the picture");
    // It is nothing of the level: it cannot be changed or saved.
    stage.session.editor.select([guest]);
    assert!(stage.session.editor.delete_selected().is_err());
    assert!(!stage.session.editor.is_dirty());
    stage.hide();
    assert_eq!(stage.session.editor.objects().count(), objects);
    assert_eq!(stage.session.editor.selection().len(), 0);
    assert_eq!(count(&stage), 0);
    assert_eq!(stage.session.editor.light(2).unwrap().intensity, 2.0);
}

/// What of a picture has to do with looks, as lines that say what differs.
fn looks(picture: &game_runtime::world::Picture<'_>) -> Vec<String> {
    let models = picture.models.iter();
    let models = models.map(|m| format!("{} tint {:.3?} glow {:.3?}", m.entity, m.tint, m.glow));
    let mut lights: Vec<String> = (picture.lights.iter())
        .map(|l| {
            format!(
                "{:?} {:.3?} color {:.3?}",
                l.entity,
                l.kind,
                l.color.to_array()
            )
        })
        .collect();
    lights.sort();
    models.chain(lights).collect()
}

#[test]
fn looks_are_those_of_the_game() {
    let roles = r#""length": 2, "roles": [
        { "name": "Lamp", "values": [
            { "of": "light", "parts": [[[0, 1, "linear"], [1, 0, "linear"], [2, 1]]] },
            { "of": "light.intensity", "parts": [[[0, -1, "linear"], [2, 8]]] },
            { "of": "light.color", "parts": [1, 0, [[0, 1, "linear"], [2, 0]]] },
            { "of": "light.range", "parts": [[[0, 0, "linear"], [2, 5]]] }] },
        { "name": "Box", "values": [
            { "of": "tint", "parts": [[[0, 0, "linear"], [2, 1]], 1, 0.5] },
            { "of": "glow", "parts": [0, [[0, -1, "linear"], [2, 4]], 0] }] },
        { "name": "Group", "values": [
            { "of": "visible", "parts": [[[0, 1, "hold"], [0.6, 0, "hold"], [1.4, 1, "hold"]]] }] },
        { "name": "Hung", "holds": [{ "at": 0.2, "to": "Below" }] },
        { "name": "Below" }]"#;
    let body = "entity 2 \"Lamp\"\n  position 0 3 0\n  light point 9 color 0.5 0.5 0.5 intensity 2\n\
                entity 3 \"Box\"\n  position 0 1 5\n  model key\n\
                entity 4 \"Group\"\n  position 3 1 5\n\
                entity 5 \"Below\"\n  parent 4\n  model key\n\
                entity 6 \"Shine\"\n  parent 5\n  light spot 9 10 20 color 1 1 1 intensity 1\n\
                entity 7 \"Hung\"\n  position 0 0 5\n  model key\n";
    let cast = [
        ("Lamp", 2),
        ("Box", 3),
        ("Group", 4),
        ("Hung", 7),
        ("Below", 5),
    ];
    let mut stage = stage("looks", roles, &cast, body);
    let mut viewport = Viewport::default();
    viewport.camera.orthographic = false;
    viewport.frame(&stage.session.editor, stage.session.shapes());
    let view = viewport.view().unwrap();
    let before = looks(&stage.session.editor.picture(&view).unwrap());
    let known = std::cell::RefCell::new(std::collections::BTreeSet::new());
    stage.against_the_game(|stage, game, time| {
        let mine = looks(&stage.session.editor.picture(&view).unwrap());
        assert_eq!(mine, looks(&game.picture()), "at {time}");
        known.borrow_mut().insert(mine.len());
    });
    // All of them, without the lamp, without the group and what hangs on it, and without both.
    assert_eq!(before.len(), 5);
    assert!(known.into_inner().len() >= 3);
    stage.hide();
    let after = looks(&stage.session.editor.picture(&view).unwrap());
    assert_eq!(after, before, "nothing of it stays");
}

#[test]
fn moving_what_it_leads_is_told_and_leaves_the_level_alone() {
    let roles = r#""length": 2, "roles": [
        { "name": "Lift", "position": [[[0, 0], [2, 4]], 1, 0] }, { "name": "Post" }]"#;
    let body =
        "entity 2 \"Lift\"\n  model key\nentity 3 \"Post\"\n  position 0 0 -4\n  model key\n";
    let mut stage = stage("hands", roles, &[("Lift", 2), ("Post", 3)], body);
    stage.show(1.0);
    let editor = &stage.session.editor;
    assert!(editor.is_led(2) && !editor.is_led(3));
    let before = stage.at(2);
    let mut viewport = Viewport::default();
    viewport.frame(&stage.session.editor, stage.session.shapes());
    viewport.camera.orthographic = false;
    let drag = |stage: &mut Stage, viewport: &mut Viewport, id: u64, cancel: bool| {
        stage.session.editor.select([id]);
        let view = viewport.view().unwrap();
        let handles = viewport.handles(&stage.session.editor);
        let arrow = handles
            .iter()
            .find(|shape| shape.handle == viewport_tools::Handle::View);
        let from = arrow.expect("the handle for all ways").points[0];
        let _ = view;
        let editor = &mut stage.session.editor;
        viewport.moved(editor, from, Keys::default());
        viewport
            .press(editor, Button::Primary, from, Keys::default())
            .unwrap();
        for step in 1..=5 {
            let to = [from[0] + 12.0 * f64::from(step), from[1]];
            viewport.moved(editor, to, Keys::default());
        }
        if cancel {
            viewport.cancel(editor);
        } else {
            let shapes = stage.session.shapes().clone();
            let editor = &mut stage.session.editor;
            viewport.release(editor, &shapes, Button::Primary).unwrap();
        }
    };
    drag(&mut stage, &mut viewport, 2, false);
    let moved = stage.at(2);
    assert!(
        (moved.translation - before.translation).length() > 0.05,
        "{moved:?}"
    );
    assert!(
        !stage.session.editor.is_dirty(),
        "the level knows nothing of it"
    );
    let news = stage.session.editor.take_by_hand();
    assert!(!news.is_empty() && news.iter().all(|hand| hand.id == 2 && !hand.cancelled));
    assert!(
        news.iter().all(|hand| hand.gesture == news[0].gesture),
        "it is one movement"
    );
    // It stays there at this time, and is led again at another.
    stage.show(1.0);
    assert_eq!(stage.at(2), moved);
    stage.show(1.5);
    stage.show(1.0);
    assert_eq!(stage.at(2), before);
    // One that is given up is where it was, and that is told.
    drag(&mut stage, &mut viewport, 2, true);
    assert_eq!(stage.at(2), before);
    let news = stage.session.editor.take_by_hand();
    assert!(news.last().is_some_and(|hand| hand.cancelled), "{news:?}");
    // Who has no place in the cutscene is an object of the level like before.
    drag(&mut stage, &mut viewport, 3, false);
    assert!(stage.session.editor.is_dirty());
    assert!(stage.session.editor.take_by_hand().is_empty());
    assert!(stage.session.editor.undo());
    // Unless whatever moves is to become keys.
    stage.show_led(1.0, true);
    assert!(stage.session.editor.is_led(3));
    drag(&mut stage, &mut viewport, 3, false);
    assert!(!stage.session.editor.is_dirty());
    assert!(!stage.session.editor.take_by_hand().is_empty());
}

#[test]
fn the_level_is_changed_as_it_is_and_not_as_it_shows() {
    let roles = r#""length": 2, "roles": [{ "name": "Lift", "position": [8, 1, 0] }]"#;
    let body = "entity 2 \"Lift\"\n  position 1 0 0\n  model key\n\
                entity 3 \"Box\"\n  position 4 0 0\n  model key\n";
    let mut stage = stage("structure", roles, &[("Lift", 2)], body);
    stage.show(1.0);
    let shown = stage.at(2);
    // A group of both: they stay where the level has them.
    stage.session.editor.select([2, 3]);
    stage.session.editor.group_selected("Group").unwrap();
    stage.show(1.0);
    same(stage.at(2), shown, 1e-4, "the cutscene still leads it");
    stage.hide();
    let near = |id: u64, x: f32| (stage.at(id).translation - Vec3::new(x, 0.0, 0.0)).length();
    assert!(near(2, 1.0) < 1e-4 && near(3, 4.0) < 1e-4);
}

#[test]
fn who_plays_is_a_step_of_the_level() {
    let roles = r#""length": 2, "roles": [{ "name": "Lift", "position": [8, 1, 0] }]"#;
    let body = "entity 2 \"Lift\"\n  model key\nentity 3 \"Box\"\n  position 4 0 0\n  model key\n";
    let mut stage = stage("players", roles, &[("Lift", 2)], body);
    let session = &mut stage.session;
    assert_eq!(session.scene_of(SCENE), Some(1));
    session.set_player(SCENE, "Lift", Some(3)).unwrap();
    assert_eq!(session.players_of(SCENE).get("Lift"), Some(&3));
    stage.show(1.0);
    assert!(stage.session.editor.is_led(3) && !stage.session.editor.is_led(2));
    assert!(stage.session.editor.undo());
    stage.show(1.0);
    assert!(stage.session.editor.is_led(2) && !stage.session.editor.is_led(3));
    // A cutscene that no object has yet comes into the level with its first player.
    stage.session.editor.select([1]);
    stage.session.editor.delete_selected().unwrap();
    stage.session.set_player(SCENE, "Lift", Some(2)).unwrap();
    let owner = stage.session.scene_of(SCENE).unwrap();
    assert_eq!(stage.at(owner).translation, Vec3::from(DVec3::ZERO));
    assert_eq!(stage.session.players_of(SCENE).get("Lift"), Some(&2));
}

#[test]
fn zz_debug() {
    let roles = r#""length": 3, "roles": [
        { "name": "Guard", "position": [[[0, 0, "linear"], [3, 4]], null, null],
          "clips": [{ "at": 0, "length": 1.5, "clip": "walk", "looping": true }] },
        { "name": "Sword", "holds": [{ "at": 0.5, "length": 1, "to": "Guard", "joint": "arm.r" }] }]"#;
    let body = "entity 2 \"Guard\"\n  position 0 0.9 0\n  model figure animation \"idle\"\n\
                entity 3 \"Sword\"\n  position 5 1 5\n  model key\n";
    let mut stage = stage("debug", roles, &[("Guard", 2), ("Sword", 3)], body);
    let mut game = stage.session.play(GameOptions::default()).unwrap();
    for _ in 0..50 {
        game.step().unwrap();
        let Some(now) = game.world().sequence(1) else {
            continue;
        };
        stage.show(now.time);
        let pose = stage.session.editor.act().objects[&2].pose.clone().unwrap();
        let arm = pose
            .joints
            .iter()
            .find(|(name, _)| *name == "arm.r")
            .unwrap()
            .1;
        println!(
            "{:.4} arm {:.4} game {:?} {:.4} mine {:?} {:.4}",
            now.time,
            arm.rotation.x,
            in_game(&game, 3).translation,
            in_game(&game, 3).rotation.x,
            stage.at(3).translation,
            stage.at(3).rotation.x
        );
    }
}
