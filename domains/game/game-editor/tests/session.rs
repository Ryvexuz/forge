//! A level open in the editor, with real files around it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use foundation::intersect::DRay;
use foundation::quat::Quat;
use foundation::rng::Rng;
use foundation::transform::Transform;
use foundation::vec::{DVec3, Vec3};
use game_editor::heights::{self, UNREAL};
use game_editor::level_edit::{Has, Shapes as _, Viewport};
use game_editor::session::Session;
use game_runtime::world::{GameOptions, Picture, STEP};
use game_script::GameHost as _;
use live_link::land::Rect;
use live_link::level_document::{
    Body, Collider, Components, Entity, GroundLayer, LayerMix, LevelDocument, Shape, Terrain,
};
use viewport_tools::Side;

/// A copy of the example game that is gone when the test is over.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let to = std::env::temp_dir().join(format!("forge-session-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&to);
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../platform/game-script/examples/key_and_door");
        copy(&from, &to);
        Self(to.canonicalize().unwrap())
    }

    fn open(&self) -> Session {
        Session::open(&self.0.join("levels/gate.bslevel")).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Lets frames pass until `done`.
fn until(session: &mut Session, what: &str, mut done: impl FnMut(&Session) -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        session.update();
        if done(session) {
            return;
        }
        assert!(Instant::now() < end, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn loaded(session: &Session) -> bool {
    session.loading() == 0 && session.model("door_model").is_some()
}

fn shown(picture: &Picture<'_>, model: &str) -> usize {
    picture.models.iter().filter(|m| m.model == model).count()
}

#[test]
fn unsaved_work_can_be_played_and_leaves_no_trace() {
    let folder = Folder::new("play");
    let mut session = folder.open();
    until(&mut session, "the models", loaded);
    assert_eq!(session.problems(), []);
    let before = session.editor.level().clone();
    let file = fs::read(session.path()).unwrap();

    let id = session
        .place("models/key.glb", DVec3::new(1.0, 0.0, 2.0))
        .unwrap();
    assert_eq!(
        session.editor.level().assets.len(),
        before.assets.len(),
        "the key was in the level already"
    );
    let changed = session.editor.level().clone();
    let mut game = session.play(GameOptions::default()).unwrap();
    let key = session.editor.model(id).unwrap().asset.clone();
    let keys = shown(&game.picture(), &key);
    assert!(keys >= 2, "the placed key and the one of the level");
    for _ in 0..120 {
        game.step().unwrap();
    }
    assert_eq!(game.take_faults().len(), 0);
    drop(game);

    assert_eq!(*session.editor.level(), changed);
    assert_eq!(fs::read(session.path()).unwrap(), file);
    assert!(session.editor.is_dirty() && !session.changed_outside());
    assert!(session.editor.undo());
    assert_eq!(*session.editor.level(), before);
}

#[test]
fn a_file_from_the_project_brings_all_it_needs() {
    let folder = Folder::new("place");
    let root = &folder.0;
    // The door as a text file with its buffer beside it, in a folder with a space in its name.
    let glb = fs::read(root.join("models/door.glb")).unwrap();
    let length = |at: usize| u32::from_le_bytes(glb[at..at + 4].try_into().unwrap()) as usize;
    let json = std::str::from_utf8(&glb[20..20 + length(12)]).unwrap();
    let data = &glb[28 + length(12)..];
    fs::create_dir_all(root.join("new parts")).unwrap();
    fs::write(root.join("new parts/My data.bin"), data).unwrap();
    let json = json.replacen(
        "\"byteLength\"",
        "\"uri\":\"My%20data.bin\",\"byteLength\"",
        1 + json[..json.find("\"buffers\"").unwrap()]
            .matches("\"byteLength\"")
            .count(),
    );
    // Only the buffer itself may name the file.
    let (views, buffers) = json.split_at(json.find("\"buffers\"").unwrap());
    let json = views.replace("\"uri\":\"My%20data.bin\",", "") + buffers;
    fs::write(root.join("new parts/2 Doors.gltf"), json).unwrap();

    let mut session = folder.open();
    let before = session.editor.level().clone();
    let id = session
        .place("new parts/2 Doors.gltf", DVec3::ZERO)
        .unwrap();
    let level = session.editor.level();
    assert_eq!(level.entities[&id].name, "2 Doors");
    assert_eq!(level.assets["_2_doors"].path, "new parts/2 Doors.gltf");
    assert_eq!(level.assets["my_data"].path, "new parts/My data.bin");
    until(&mut session, "the door", |s| s.model("_2_doors").is_some());
    session.play(GameOptions::default()).unwrap();
    // One step takes back the object and its files.
    assert!(session.editor.undo());
    assert_eq!(*session.editor.level(), before);

    for (path, why) in [
        ("models/none.glb", "none.glb"),
        ("scripts/door.luau", "by itself"),
        ("make_models.py", "no file that a level can use"),
        ("../outside.glb", "outside"),
    ] {
        let error = session.place(path, DVec3::ZERO).unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
    }
    assert_eq!(*session.editor.level(), before);
}

/// An editor for sound banks writes the bank, and the level has to follow.
#[test]
fn a_sound_bank_brings_its_sounds_now_and_when_it_gets_more() {
    let folder = Folder::new("bank");
    let root = &folder.0;
    fs::create_dir_all(root.join("audio")).unwrap();
    for name in ["one", "two"] {
        let to = root.join(format!("audio/{name}.wav"));
        fs::copy(root.join("sounds/pickup.wav"), to).unwrap();
    }
    let write = |sounds: &[&str]| {
        let events = sounds
            .iter()
            .enumerate()
            .map(|(at, sound)| format!(r#""event_{at}": {{ "sound": "{sound}" }}"#));
        let events = events.collect::<Vec<_>>().join(", ");
        let text = format!(r#"{{ "version": 1, "events": {{ {events} }} }}"#);
        fs::write(root.join("audio/house.bsbank"), text).unwrap();
    };
    let mut session = folder.open();
    let before = session.editor.level().clone();
    write(&[]);
    let error = session.place("audio/house.bsbank", DVec3::ZERO);
    assert!(error.unwrap_err().to_string().contains("no events"));
    write(&["none.wav"]);
    let error = session.place("audio/house.bsbank", DVec3::ZERO);
    assert!(error.unwrap_err().to_string().contains("`none.wav`"));
    assert_eq!(*session.editor.level(), before);

    // Beside the bank, by the name in the level, and by the path in the project.
    write(&["one.wav", "alarm", "sounds/door_open.wav"]);
    let id = session.place("audio/house.bsbank", DVec3::ZERO).unwrap();
    let level = session.editor.level();
    assert_eq!(level.assets.len(), before.assets.len() + 2);
    assert_eq!(level.assets["one"].path, "audio/one.wav");
    let parts = session.editor.components(id).unwrap();
    let sound = parts.sound.as_ref().unwrap();
    assert_eq!(sound.asset, "house");
    assert_eq!(sound.event.as_deref(), Some("event_0"));
    session.play(GameOptions::default()).unwrap();
    session.save(false).unwrap();

    write(&["one.wav", "two.wav"]);
    let saved = session.editor.level().clone();
    session.play(GameOptions::default()).unwrap();
    assert_eq!(*session.editor.level(), saved, "playing changes nothing");
    session.save(false).unwrap();
    assert!(!session.editor.is_dirty());
    assert_eq!(session.editor.level().assets["two"].path, "audio/two.wav");
    let mut again = folder.open();
    assert_eq!(again.editor.level(), session.editor.level());
    again.play(GameOptions::default()).unwrap();
}

#[test]
fn models_follow_their_files() {
    let folder = Folder::new("follow");
    let key = folder.0.join("models/key.glb");
    let mut session = folder.open();
    until(&mut session, "the models", loaded);
    let corners = |s: &Session| {
        s.model("key_model")
            .unwrap()
            .solid
            .triangles()
            .vertices
            .len()
    };
    let old = corners(&session);

    // Another program writes a new version, first only a part of it.
    let new = fs::read(folder.0.join("models/wall.glb")).unwrap();
    fs::write(&key, &new[..new.len() / 2]).unwrap();
    until(&mut session, "the half file", |s| !s.problems().is_empty());
    assert_eq!(corners(&session), old, "the last good one stays");
    fs::write(&key, &new).unwrap();
    until(&mut session, "the new file", |s| corners(s) != old);
    assert_eq!(session.problems(), []);

    // Saving and playing take the new file, although the level names the old.
    session.play(GameOptions::default()).unwrap();
    session.save(false).unwrap();
    let saved = LevelDocument::load_from_path(session.path()).unwrap();
    assert_eq!(saved.assets["key_model"].bytes, new.len() as u64);
    assert_eq!(saved.verify_assets(&folder.0), []);
    assert!(!session.editor.is_dirty());

    fs::remove_file(&key).unwrap();
    until(&mut session, "the loss", |s| !s.problems().is_empty());
    let (name, problem) = session.problems()[0];
    assert_eq!(name, "key_model");
    assert!(problem.contains("missing"), "{problem}");
    let error = session.play(GameOptions::default()).err().unwrap();
    assert!(error.contains("key_model"), "{error}");
    // Work can be saved all the same.
    session.save(false).unwrap();
}

#[test]
fn changes_of_others_are_not_overwritten() {
    let folder = Folder::new("others");
    let mut session = folder.open();
    session.place("models/key.glb", DVec3::ZERO).unwrap();
    let path = session.path().to_path_buf();
    let mut theirs = fs::read(&path).unwrap();
    theirs.extend(b"\n");
    fs::write(&path, &theirs).unwrap();
    assert!(session.changed_outside());
    let error = session.save(false).unwrap_err().to_string();
    assert!(error.contains("another program"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), theirs);
    session.save(true).unwrap();
    assert!(!session.changed_outside() && !session.editor.is_dirty());

    let mine = session.editor.level().clone();
    session.place("models/key.glb", DVec3::ZERO).unwrap();
    session.reload().unwrap();
    assert_eq!(*session.editor.level(), mine);

    // A copy goes into the project, not elsewhere and not over another file.
    let other = path.with_file_name("vault.bslevel");
    assert!(session.save_as(&other, false).is_err());
    assert!(
        session
            .save_as(&std::env::temp_dir().join("x.bslevel"), false)
            .is_err()
    );
    let copy = path.with_file_name("gate two.bslevel");
    session.save_as(&copy, false).unwrap();
    assert_eq!(session.path(), copy);
    assert_eq!(LevelDocument::load_from_path(&copy).unwrap(), mine);
}

#[test]
fn a_new_level_starts_empty_and_is_unsaved() {
    let folder = Folder::new("new");
    let path = folder.0.join("levels/third.bslevel");
    let mut session = Session::create(&path, LevelDocument::new("third")).unwrap();
    assert!(session.editor.is_dirty() && !path.exists());
    assert_eq!(session.root(), folder.0);
    session.place("models/wall.glb", DVec3::ZERO).unwrap();
    // It plays before it was ever saved.
    let game = session.play(GameOptions::default()).unwrap();
    assert_eq!(shown(&game.picture(), "wall"), 1);
    session.save(false).unwrap();
    assert!(!session.editor.is_dirty() && path.exists());
    assert!(Session::create(&path, LevelDocument::new("again")).is_err());
}

#[test]
fn things_are_put_down_on_what_is_under_the_mouse() {
    let folder = Folder::new("surface");
    let path = folder.0.join("levels/third.bslevel");
    let mut session = Session::create(&path, LevelDocument::new("third")).unwrap();
    let id = session
        .place("models/wall.glb", DVec3::new(0.0, 5.0, 0.0))
        .unwrap();
    until(&mut session, "the wall", |s| s.model("wall").is_some());
    let bounds = session.shapes().bounds(&session.editor, id).unwrap();

    let mut viewport = Viewport::default();
    viewport.resize([800.0, 600.0]);
    viewport.camera.stand(Side::Top);
    viewport.frame(&session.editor, session.shapes());
    let over = |viewport: &Viewport, session: &Session, x: f64, z: f64| {
        let view = viewport.view().unwrap();
        let cursor = view.project(DVec3::new(x, 0.0, z)).unwrap();
        session.surface(viewport, cursor).unwrap()
    };
    let far = bounds.max.x + 1.0;
    let middle = viewport
        .view()
        .unwrap()
        .project(DVec3::new(0.0, 5.0, 0.0))
        .unwrap();
    let top = session.surface(&viewport, middle).unwrap();
    let down = DRay::new(DVec3::new(0.0, 9.0, 0.0), -DVec3::Y);
    let fall = session.shapes().hit(&session.editor, id, down).unwrap();
    assert!((top.y - (5.0 + 9.0 - fall)).abs() < 1e-6, "{top:?}");
    assert!(top.y > 5.0 && top.y <= 5.0 + bounds.max.y);
    assert!(over(&viewport, &session, far * 4.0, 0.0).y.abs() < 1e-9);
    session
        .editor
        .edit("ground", |tx| {
            let mut ground = Terrain::flat(200.0);
            ground.settle().heights.fill(2.0);
            *tx.terrain() = Some(ground);
            Ok(())
        })
        .unwrap();
    let at = over(&viewport, &session, far * 4.0, 0.0);
    assert!((at.y - 2.0).abs() < 1e-6, "{at:?} {far}");
}

#[test]
fn the_editor_shows_objects_where_the_game_puts_them() {
    let folder = Folder::new("places");
    let path = folder.0.join("levels/third.bslevel");
    let mut session = Session::create(&path, LevelDocument::new("third")).unwrap();
    let mut rng = Rng::from_seed(11);
    let mut ids: Vec<u64> = Vec::new();
    // Towers of stretched, mirrored and turned objects on each other.
    for i in 0..60 {
        let id = session.place("models/key.glb", DVec3::ZERO).unwrap();
        let above = (i % 6 != 0).then(|| ids[ids.len() - 1]);
        let mut some =
            |low: f32, high: f32| Vec3::from_array([(); 3].map(|()| rng.range_f32(low, high)));
        let (at, axis, scale) = (some(-3.0, 3.0), some(0.1, 1.0), some(-2.0, 2.0));
        session
            .editor
            .edit("stack", |tx| {
                let entity = tx.entity(id)?;
                entity.parent = above;
                entity.transform = Transform::new(
                    at,
                    Quat::from_axis_angle(axis.normalize(), at.x),
                    // Not close to zero, where nothing is left to compare.
                    Vec3::from_array(scale.to_array().map(|v| v + 0.3_f32.copysign(v))),
                );
                Ok(())
            })
            .unwrap();
        ids.push(id);
    }
    let game = session.play(GameOptions::default()).unwrap();
    let picture = game.picture();
    assert_eq!(picture.models.len(), ids.len());
    for shown in &picture.models {
        let here = session.editor.world_matrix(shown.entity);
        for (row, there) in shown.place.iter().enumerate() {
            for (column, there) in there.iter().enumerate() {
                let here = here.cols[column].to_array()[row];
                let size = here.abs().max(1.0);
                assert!((here - f64::from(*there)).abs() < 1e-3 * size);
            }
        }
    }
}

#[test]
fn large_ground_is_made_saved_and_played() {
    let folder = Folder::new("land");
    let mut session = folder.open();
    session
        .editor
        .edit("Remove Ground", |tx| {
            *tx.terrain() = None;
            Ok(())
        })
        .unwrap();
    session.create_land(8).unwrap();
    let file = folder.0.join("levels/gate.land");
    let empty = fs::read(&file).unwrap();
    let raise = |session: &mut Session, place: [f64; 2]| {
        let brush = game_editor::level_edit::Brush::default();
        let tool = game_editor::level_edit::Tool::Raise { rate: 5.0 };
        session.editor.begin_stroke(brush, tool).unwrap();
        session.editor.stroke_to(place, 1.0);
        session.editor.finish_stroke().unwrap();
    };
    let height = |session: &Session, place: [f64; 2]| session.editor.ground_at([place])[0].y;
    raise(&mut session, [100.0, 60.0]);
    assert!((height(&session, [100.0, 60.0]) - 5.0).abs() < 0.01);

    // Nothing is written before it is saved, but things in a game stand on it.
    let collider = Collider::new(Shape::Box([1.0; 3]), Body::Dynamic { mass: 5.0 });
    let components = Components {
        collider: Some(collider),
        ..Components::default()
    };
    let block = Entity::new("Block", components).at([100.0, 5.6, 60.0]);
    let block = session.editor.add(block).unwrap();
    assert_eq!(fs::read(&file).unwrap(), empty);
    let mut game = session.play(GameOptions::default()).unwrap();
    for _ in 0..120 {
        game.frame(STEP).unwrap();
    }
    let at = game.world().transform(block).unwrap().translation;
    assert!((at.y - 5.5).abs() < 0.03, "{at:?}");
    drop(game);

    session.save(false).unwrap();
    assert_ne!(fs::read(&file).unwrap(), empty);
    assert!(!session.editor.is_dirty());
    let opened = folder.open();
    assert_eq!(opened.problems(), []);
    assert!((height(&opened, [100.0, 60.0]) - 5.0).abs() < 0.01);

    // Another level gets ground of its own.
    let other = folder.0.join("levels/other.bslevel");
    session.save_as(&other, false).unwrap();
    raise(&mut session, [-90.0, 0.0]);
    session.save(false).unwrap();
    let [first, second] = [&folder.0.join("levels/gate.bslevel"), &other]
        .map(|path| height(&Session::open(path).unwrap(), [-90.0, 0.0]));
    assert_eq!(first, 0.0);
    assert!((second - 5.0).abs() < 0.01);

    // A step before the last time it was saved can still be taken back.
    assert!((0..3).all(|_| session.editor.undo()));
    assert_eq!(height(&session, [100.0, 60.0]), 0.0);
    session.save(false).unwrap();
    assert_eq!(height(&Session::open(&other).unwrap(), [100.0, 60.0]), 0.0);

    fs::write(&file, b"nothing").unwrap();
    let broken = folder.open();
    assert_eq!(broken.problems().len(), 1, "{:?}", broken.problems());
}

fn without_ground(session: &mut Session) {
    let bare = session.editor.edit("Remove Ground", |tx| {
        *tx.terrain() = None;
        Ok(())
    });
    bare.unwrap();
}

/// Hills that need all 16 bits.
fn hills(x: usize, z: usize) -> u16 {
    let wave = (x as f64 * 0.05).sin() * (z as f64 * 0.031).cos();
    (32_768.0 + 30_000.0 * wave) as u16
}

fn raw(side: usize) -> Vec<u8> {
    let points = (0..side * side).map(|i| hills(i % side, i / side));
    points.flat_map(u16::to_le_bytes).collect()
}

#[test]
fn heights_come_and_go_as_pictures() {
    let folder = Folder::new("heights");
    let mut session = folder.open();
    without_ground(&mut session);
    let [first, again, png] = ["a.r16", "b.raw", "c.png"].map(|name| folder.0.join(name));
    fs::write(&first, raw(65)).unwrap();
    let import = |session: &mut Session, path: &Path| {
        let new = session.heights_from(path, UNREAL).run()?;
        let note = new.note.clone();
        session.take_heights(new).map_err(|e| e.to_string())?;
        Ok::<_, String>(note)
    };
    import(&mut session, &first).unwrap();
    let ground = session.editor.level().terrain.clone().unwrap();
    assert_eq!(ground.size, 64.0);
    let field = ground.heightfield.as_ref().unwrap();
    assert_eq!((field.ncols, field.nrows), (65, 65));
    // As Unreal has it: 32768 is zero, and 128 more are a metre.
    let wanted = (f64::from(hills(7, 40)) - 32_768.0) / 128.0;
    assert!((f64::from(field.heights[40 * 65 + 7]) - wanted).abs() < 1e-4);

    // The same numbers come out in both kinds of file, and go in again.
    let export = |session: &Session, path: &Path, range| {
        let export = session.heights_to(path, range).unwrap();
        export.run()
    };
    export(&session, &again, UNREAL).unwrap();
    assert_eq!(fs::read(&again).unwrap(), raw(65));
    export(&session, &png, UNREAL).unwrap();
    import(&mut session, &png).unwrap();
    let after = session.editor.level().terrain.clone().unwrap();
    assert_eq!(after.heightfield, ground.heightfield);

    // What does not fit is not cut off.
    let error = export(&session, &again, [-10.0, 10.0]).unwrap_err();
    assert!(error.contains("more than from black to white"), "{error}");
    assert_eq!(fs::read(&again).unwrap(), raw(65));
    let span = heights::span(session.editor.level().terrain.as_ref().unwrap()).unwrap();
    export(&session, &again, span).unwrap();
    let ends = fs::read(&again).unwrap();
    let ends = ends.chunks(2).map(|v| u16::from_le_bytes([v[0], v[1]]));
    assert_eq!(ends.clone().min(), Some(0));
    assert_eq!(ends.max(), Some(u16::MAX));

    for (name, bytes, problem) in [
        ("odd.r16", vec![0; 9], "no square"),
        ("wide.r16", vec![0; 12], "no square"),
        ("not.png", vec![0; 12], "not.png"),
        ("not.tif", vec![0; 8], ".png, .r16 or .raw"),
    ] {
        let path = folder.0.join(name);
        fs::write(&path, bytes).unwrap();
        let error = import(&mut session, &path).unwrap_err();
        assert!(error.contains(problem), "{name}: {error}");
    }
    let new = session.heights_from(&first, UNREAL).run().unwrap();
    session.editor.undo();
    let late = session.take_heights(new).unwrap_err().to_string();
    assert!(late.contains("has changed since"), "{late}");
}

#[test]
fn a_large_picture_makes_large_ground_and_keeps_its_layers() {
    let folder = Folder::new("heights-wide");
    let mut session = folder.open();
    without_ground(&mut session);
    let path = folder.0.join("hills.r16");
    // Grass on the left, rock on the right.
    let mut small = Terrain::flat(1200.0);
    small.layers = ["Grass", "Rock"].map(GroundLayer::new).to_vec();
    small.mix = Some(LayerMix {
        ncols: 2,
        nrows: 2,
        shares: vec![255, 0, 0, 255, 255, 0, 0, 255],
    });
    let put = session.editor.edit("Ground", |tx| {
        *tx.terrain() = Some(small);
        Ok(())
    });
    put.unwrap();
    // 10 tiles of 128 cells, and one point more.
    let side = 1281;
    fs::write(&path, raw(side)).unwrap();
    let new = session.heights_from(&path, UNREAL).run().unwrap();
    session.take_heights(new).unwrap();
    let scratch = fs::read_dir(folder.0.join(".broadsword"));
    let left: Vec<_> = (scratch.into_iter().flatten().flatten())
        .map(|entry| entry.file_name())
        // Small versions of pictures are kept there as well, and stay.
        .filter(|name| name != "pictures")
        .collect();
    assert!(left.is_empty(), "nothing stays behind: {left:?}");
    let ground = session.editor.level().terrain.clone().unwrap();
    let land = ground.land.as_ref().unwrap();
    assert_eq!((ground.size, land.tiles(), land.layers()), (1200.0, 10, 2));
    for [x, z] in [[0, 0], [700, 300], [1280, 1280]] {
        let wanted = (f64::from(hills(x, z)) - 32_768.0) / 128.0;
        let height = land.height([x as f64, z as f64]).unwrap();
        // Large ground keeps its heights in steps of 2 mm.
        assert!((height - wanted).abs() < 0.0011, "{height} {wanted}");
    }
    let shares = |x: usize| {
        let rect = Rect {
            columns: x..=x,
            rows: 9..=9,
        };
        land.patch(rect).unwrap().shares
    };
    assert_eq!([shares(0), shares(1280)], [[255, 0], [0, 255]]);
    assert_eq!(shares(640), [128, 127]);
    session.save(false).unwrap();
    assert_eq!(folder.open().problems(), []);

    // Out again, and in from a picture with fewer points, evenly spread.
    let out = folder.0.join("out.png");
    session.heights_to(&out, UNREAL).unwrap().run().unwrap();
    let file = fs::File::open(&out).unwrap();
    let picture = mediaio::grey16::read_png(file, side).unwrap();
    assert_eq!(picture.width, side);
    let far = (0..side * side)
        .map(|i| picture.values[i].abs_diff(hills(i % side, i / side)))
        .max();
    assert!(far <= Some(1), "{far:?}");
    let slope = |i: usize| (((i % 101) * 600) as u16).to_le_bytes();
    fs::write(&path, (0..101 * 101).flat_map(slope).collect::<Vec<_>>()).unwrap();
    let new = session.heights_from(&path, [0.0, 65.535]).run().unwrap();
    assert!(new.note.contains("spread over the 1281"), "{}", new.note);
    session.take_heights(new).unwrap();
    let height = |session: &Session, x: f64| session.editor.ground_at([[x, 5.0]])[0].y;
    for x in [-599.0, -300.0, 1.5, 450.0] {
        let wanted = (x + 600.0) / 1200.0 * 60.0;
        assert!((height(&session, x) - wanted).abs() < 0.01);
    }
    let layers = session.editor.level().terrain.as_ref().unwrap();
    assert_eq!(layers.land.as_ref().unwrap().layers(), 2);
    // It is in the file once it is saved, and the step before can be taken back.
    session.save(false).unwrap();
    assert!((height(&folder.open(), 1.5) - 30.075).abs() < 0.01);
    assert!(session.editor.undo());
    assert!((height(&session, 0.0) - 60.0 / 2.0).abs() > 0.5);
}

/// Menus and the like that no object names are in the level for its scripts.
#[test]
fn files_for_scripts_are_listed_renamed_and_removed_with_their_parts() {
    let folder = Folder::new("scripts");
    let root = &folder.0;
    let fire = vfx::ReadyMade::named("Campfire").unwrap();
    fire.bring(root).unwrap();
    let fire = vfx::EffectDef::from_json(fire.text).unwrap();
    let picture = *fire.pictures().first().unwrap();
    for name in ["pause", "score"] {
        let image = game_ui::PartDef::new(game_ui::Part::Image).with("picture", picture);
        let screen = game_ui::ScreenDef {
            root: image,
            ..Default::default()
        };
        let to = root.join(format!("{name}.bsui"));
        fs::write(to, screen.to_json().unwrap()).unwrap();
    }
    let mut session = folder.open();
    let before = session.editor.level().clone();
    let names = |session: &mut Session| {
        let names = session.other_files().iter().map(|file| file.name.clone());
        names.collect::<Vec<_>>()
    };
    let there = names(&mut session);
    let used = before.used_assets();
    assert!(there.iter().all(|name| !used.contains(name.as_str())));
    // The player's script requires `lib/steer`, and materials their pictures, sounds and dust.
    assert!(!there.contains(&"steer".to_owned()), "{there:?}");
    let of_materials = (before.assets.iter())
        .filter(|(name, asset)| {
            asset.path.starts_with("materials/") && !used.contains(name.as_str())
        })
        .inspect(|(name, _)| assert!(!there.contains(name), "{name}"))
        .count();
    assert!(of_materials > 0);
    let needed = 1 + of_materials;
    assert_eq!(there.len() + needed + used.len(), before.assets.len());

    let pause = session.use_file("pause.bsui", "Add File", 1).unwrap();
    session.use_file("score.bsui", "Add File", 2).unwrap();
    let assets = &session.editor.level().assets;
    assert_eq!(assets.len(), before.assets.len() + 3);
    assert!(assets.values().any(|asset| asset.path == picture));
    let mut wanted = there.clone();
    wanted.extend(["pause".to_owned(), "score".to_owned()]);
    wanted.sort();
    assert_eq!(names(&mut session), wanted, "the picture is part of them");

    session.rename_file(&pause, "stop", 3).unwrap();
    assert_eq!(session.editor.level().assets["stop"].path, "pause.bsui");
    session.play(GameOptions::default()).unwrap();
    let error = session.rename_file("stop", "score", 4).unwrap_err();
    assert!(error.to_string().contains("already"), "{error}");
    assert!(session.rename_file("stop", "no name", 5).is_err());
    let door = session.remove_file("door", 6).unwrap_err();
    assert!(door.to_string().contains("uses `door`"), "{door}");

    // The other one still needs the picture.
    session.remove_file("stop", 7).unwrap();
    let assets = &session.editor.level().assets;
    assert_eq!(assets.len(), before.assets.len() + 2);
    session.remove_file("score", 8).unwrap();
    assert_eq!(*session.editor.level(), before);
    session.editor.undo();
    assert_eq!(names(&mut session).len(), there.len() + 1);
}

/// The commands that make a level again add its files by their names, whatever others bring along.
#[test]
fn a_file_gets_its_name_from_one_that_only_came_along() {
    let folder = Folder::new("names");
    let root = &folder.0;
    let fire = vfx::ReadyMade::named("Campfire").unwrap();
    fire.bring(root).unwrap();
    let fire = vfx::EffectDef::from_json(fire.text).unwrap();
    let picture = *fire.pictures().first().unwrap();
    let screen = |picture: Option<&str>| {
        let mut image = game_ui::PartDef::new(game_ui::Part::Image);
        if let Some(picture) = picture {
            image = image.with("picture", picture);
        }
        let screen = game_ui::ScreenDef {
            root: image,
            ..Default::default()
        };
        screen.to_json().unwrap()
    };
    fs::write(root.join("pause.bsui"), screen(Some(picture))).unwrap();
    let mut session = folder.open();
    session.use_file_as("pause.bsui", "pause", 1).unwrap();
    let of = |session: &Session, path: &str| {
        let mut all = session.editor.level().assets.iter();
        all.find(|(_, asset)| asset.path == path).unwrap().0.clone()
    };
    let taken = of(&session, picture);
    fs::write(root.join("other.bsui"), screen(None)).unwrap();
    session.files_changed();
    session.use_file_as("other.bsui", &taken, 2).unwrap();
    assert_eq!(of(&session, "other.bsui"), taken);
    // The picture is still there, and can have a name of its own.
    assert_ne!(of(&session, picture), taken);
    session.use_file_as(picture, "flames", 3).unwrap();
    assert_eq!(of(&session, picture), "flames");
    // A file that scripts know by its name keeps it.
    let error = session.use_file_as(picture, "pause", 4).unwrap_err();
    assert!(error.to_string().contains("already"), "{error}");
}

#[test]
fn a_sword_hangs_in_the_hand_of_a_figure() {
    let folder = Folder::new("joint");
    let mut session = folder.open();
    until(&mut session, "the figure", |session| {
        loaded(session) && session.model("player_model").is_some()
    });
    let editor = &mut session.editor;
    let mut sword = Entity::new("Sword", Components::default());
    sword.parent = Some(3);
    sword.transform.translation = Vec3::new(0.5, 0.2, -0.3);
    let sword = editor.add(sword).unwrap();
    let first = editor.level().clone();
    let place = |editor: &game_editor::level_edit::LevelEditor| editor.stands(sword).translation;
    let near = |a: Vec3, b: Vec3| assert!((a - b).length() < 1e-5, "{a:?} {b:?}");
    let before = place(editor);

    // On another joint it stays where it is, and its place is next to that joint.
    let names = editor.joints_above(sword);
    assert_eq!(names.len(), 7, "{names:?}");
    assert!(names.contains(&"arm.r"));
    assert!(editor.joints_above(3).is_empty());
    editor.hang(&[sword], Some("arm.r"), Some(1)).unwrap();
    near(place(editor), before);
    let arm = Vec3::new(0.29, 0.42, 0.0);
    let local = editor.local(sword).unwrap().translation;
    near(local, Vec3::new(0.5, 0.2, -0.3) - arm);

    // It is there in the picture, moves along with the figure, and handles move it in the world.
    let nothing = |_: u64, at: &mut Transform| at.translation = Vec3::ZERO;
    editor
        .change_places("Move", None, &[sword], nothing)
        .unwrap();
    near(place(editor), Vec3::new(0.29, 0.91 + 0.42, 9.0));
    editor.select([3]);
    let turn = Quat::from_axis_angle(Vec3::Y, std::f32::consts::FRAC_PI_2);
    editor
        .change_places("Rotate", None, &[3], |_, at| at.rotation = turn)
        .unwrap();
    near(place(editor), Vec3::new(0.0, 1.33, 9.0 - 0.29));
    editor.select([sword]);
    let from = place(editor);
    assert!(editor.begin_drag());
    let by = DVec3::new(0.3, 0.1, -0.2);
    editor.drag_to(&viewport_tools::Change::Move(by));
    editor.finish_drag("Move").unwrap();
    near(place(editor), from + Vec3::from(by));

    // A prefab does not know what it hangs on, but its copy does.
    let there = place(editor);
    editor.make_prefab(sword, "sword").unwrap();
    assert_eq!(editor.parent_joint(sword), Some("arm.r"));
    near(place(editor), there);
    let text = editor.level().to_text().unwrap();
    assert_eq!(&LevelDocument::from_text(&text).unwrap(), editor.level());

    // Next to something else there is no such joint.
    editor.reparent_selected(None).unwrap();
    assert_eq!(editor.parent_joint(sword), None);
    near(place(editor), there);
    assert!(editor.hang(&[sword], Some("arm.r"), None).is_err());

    // Hanging was one step.
    for _ in 0..6 {
        assert!(editor.undo());
    }
    assert_eq!(editor.level(), &first);

    // Below something without joints they are those of the first figure other than the object.
    let hall = editor
        .add(Entity::new("Hall", Components::default()))
        .unwrap();
    editor.select([3, sword]);
    editor.reparent_selected(None).unwrap();
    editor.reparent_selected(Some(hall)).unwrap();
    let each: Vec<_> = editor.joints_above_each(&[3, sword, hall]).collect();
    assert_eq!(each.iter().map(Vec::len).collect::<Vec<_>>(), [0, 7, 0]);
}

#[test]
fn a_script_brings_the_modules_it_requires() {
    let folder = Folder::new("modules");
    let write = |path: &str, text: &str| {
        let path = folder.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write("scripts/lib/dice.luau", "return 4\n");
    write(
        "scripts/lib/luck.luau",
        "local dice = require('./dice')\nreturn { dice = dice }\n",
    );
    write(
        "scripts/gambler.luau",
        "local luck = require('./lib/luck')\nprint(luck.dice)\n",
    );
    let mut session = folder.open();
    let paths = |session: &Session| {
        let assets = session.editor.level().assets.values();
        assets.map(|asset| asset.path.clone()).collect::<Vec<_>>()
    };
    let before = paths(&session).len();
    session
        .use_file("scripts/gambler.luau", "Add File", 1)
        .unwrap();
    let now = paths(&session);
    assert_eq!(now.len(), before + 3);
    assert!(now.contains(&"scripts/lib/dice.luau".to_owned()));

    // One that is required later comes when the level is played or saved.
    write("scripts/lib/more.luau", "return 5\n");
    write("scripts/lib/dice.luau", "return require('./more')\n");
    session.play(GameOptions::default()).unwrap();
    session.save(false).unwrap();
    assert!(paths(&session).contains(&"scripts/lib/more.luau".to_owned()));
}

/// [`Session::surface`] leaves out what the ray goes past, and has to notice everything that moves.
#[test]
fn the_place_under_the_mouse_is_that_of_a_search_through_all_objects() {
    let folder = Folder::new("near");
    let path = folder.0.join("levels/third.bslevel");
    let mut session = Session::create(&path, LevelDocument::new("third")).unwrap();
    let mut rng = Rng::from_seed(5);
    let mut ids: Vec<u64> = Vec::new();
    // Towers of stretched, mirrored and turned objects on each other.
    for i in 0..60 {
        let model = ["models/key.glb", "models/wall.glb"][i % 2];
        let id = session.place(model, DVec3::ZERO).unwrap();
        let above = (i % 4 != 0).then(|| ids[ids.len() - 1]);
        let mut some =
            |low: f32, high: f32| Vec3::from_array([(); 3].map(|()| rng.range_f32(low, high)));
        let (at, axis, scale) = (some(-9.0, 9.0), some(0.1, 1.0), some(-2.0, 2.0));
        session
            .editor
            .edit("stack", |tx| {
                let entity = tx.entity(id)?;
                entity.parent = above;
                entity.transform = Transform::new(
                    at,
                    Quat::from_axis_angle(axis.normalize(), at.x),
                    Vec3::from_array(scale.to_array().map(|v| v + 0.3_f32.copysign(v))),
                );
                Ok(())
            })
            .unwrap();
        ids.push(id);
    }
    let mut viewport = Viewport::default();
    viewport.resize([800.0, 600.0]);
    viewport.camera.stand(Side::Top);
    viewport.frame(&session.editor, session.shapes());
    let mut check = |session: &Session, when: &str| {
        let editor = &session.editor;
        let roll = editor.roll();
        assert!(roll.all().iter().map(|one| one.id).eq(editor.objects()));
        for one in roll.all() {
            assert_eq!(one.world_matrix(), editor.world_matrix(one.id), "{when}");
            assert_eq!(one.stands(), editor.stands(one.id), "{when}");
            assert_eq!(one.parent, editor.parent(one.id));
            assert_eq!(one.has.any(Has::MODEL), editor.model(one.id).is_some());
            assert_eq!(one.has.any(Has::LIGHT), editor.light(one.id).is_some());
        }
        let mut on_objects = 0;
        for _ in 0..200 {
            let cursor = [rng.range_f64(0.0, 800.0), rng.range_f64(0.0, 600.0)];
            let near = session.surface(&viewport, cursor);
            let all = viewport.surface(&session.editor, session.shapes(), cursor);
            assert_eq!(near, all, "{when}, {cursor:?}");
            on_objects += usize::from(all.is_some_and(|at| at.y.abs() > 1e-6));
        }
        assert!(on_objects > 10, "{when}: {on_objects}");
    };
    check(&session, "before the models are read");
    until(&mut session, "the models", |s| {
        s.loading() == 0 && s.model("wall").is_some() && s.model("key").is_some()
    });
    check(&session, "with the models");
    session.editor.select(ids.iter().copied().step_by(4));
    assert!(session.editor.begin_drag());
    for step in 1..4 {
        session
            .editor
            .drag_to(&viewport_tools::Change::Move(DVec3::new(
                0.0,
                0.0,
                f64::from(step),
            )));
        check(&session, "in the middle of a drag");
    }
    session.editor.finish_drag("Move").unwrap();
    check(&session, "after a drag");
    assert!(session.editor.undo());
    check(&session, "after undo");
}

fn name(session: &mut Session, name: &str) {
    let editor = &mut session.editor;
    let done = editor.edit("Name", |tx| {
        name.clone_into(tx.name());
        Ok(())
    });
    done.unwrap();
}

/// Something that is in the way where the level is written before it gets its name.
fn staged(session: &Session) -> PathBuf {
    let mut path = session.path().as_os_str().to_owned();
    path.push(format!(".{}.tmp", std::process::id()));
    path.into()
}

#[test]
fn a_level_that_is_saved_beside_the_window_is_changed_until_the_disk_has_it() {
    let folder = Folder::new("beside");
    let mut session = folder.open();
    let on_disk = |session: &Session| LevelDocument::load_from_path(session.path()).unwrap();
    session.save_beside(true);
    name(&mut session, "First");
    session.save(false).unwrap();
    assert!(session.is_saving() && session.editor.is_dirty());
    assert!(!session.changed_outside(), "it is changed here");
    // Whoever cannot go on without it waits.
    session.finish_saving();
    assert!(!session.is_saving() && !session.editor.is_dirty() && !session.changed_outside());
    assert_eq!(on_disk(&session), *session.editor.level());
    session.take_saved().unwrap().unwrap();
    assert!(session.take_saved().is_none(), "once");

    // What is done meanwhile is not saved, and a second time comes after the first.
    name(&mut session, "Second");
    session.save(false).unwrap();
    name(&mut session, "Third");
    session.finish_saving();
    assert!(session.editor.is_dirty());
    assert_eq!(on_disk(&session).name, "Second");
    session.editor.undo();
    assert!(!session.editor.is_dirty());
    session.editor.redo();
    session.save(false).unwrap();
    session.save(false).unwrap();
    session.finish_saving();
    assert_eq!(on_disk(&session).name, "Third");
    assert!(!session.editor.is_dirty());

    // Commands that wait, playing, reading it again and leaving find it on the disk.
    let begin = |session: &mut Session, name: &str| {
        self::name(session, name);
        session.save(false).unwrap();
        assert!(session.is_saving());
    };
    begin(&mut session, "For commands");
    session.set_patient(true);
    assert!(!session.is_saving());
    assert_eq!(on_disk(&session).name, "For commands");
    begin(&mut session, "For the game");
    session.to_play().unwrap();
    assert!(!session.is_saving());
    begin(&mut session, "For reading");
    session.reload().unwrap();
    assert_eq!(session.editor.level().name, "For reading");
    begin(&mut session, "For the last");
    let path = session.path().to_owned();
    drop(session);
    let level = LevelDocument::load_from_path(&path).unwrap();
    assert_eq!(level.name, "For the last");
}

#[test]
fn a_level_that_could_not_be_saved_beside_the_window_stays_changed() {
    let folder = Folder::new("beside-fails");
    let mut session = folder.open();
    let before = fs::read(session.path()).unwrap();
    session.save_beside(true);
    name(&mut session, "Lost");
    let staged = staged(&session);
    fs::create_dir(&staged).unwrap();
    session.save(false).unwrap();
    let mut said = None;
    let end = Instant::now() + Duration::from_secs(60);
    while said.is_none() {
        assert!(Instant::now() < end, "nobody says anything");
        said = session.take_saved();
    }
    let error = said.unwrap().unwrap_err().to_string();
    assert!(error.contains("gate.bslevel"), "{error}");
    assert!(session.editor.is_dirty() && !session.is_saving());
    assert_eq!(fs::read(session.path()).unwrap(), before);
    // The next time it works.
    fs::remove_dir(&staged).unwrap();
    session.save(false).unwrap();
    session.finish_saving();
    session.take_saved().unwrap().unwrap();
    assert!(!session.editor.is_dirty());
}
