//! What a frame describes, how it looks and how it sounds.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use game_audio::{AudioEngine, EngineConfig};
use game_runtime::world::{Model, Overlay, Picture, STEP, Show, SoundCommand, Speaker};
use game_script::{AnimationRequest, GameHost as _};
use gpu::scene::SceneCapture;
use live_link::level_document::{AssetKind, LevelDocument};

use crate::support::{Folder, key_and_door, start, stick, wait};

#[test]
fn a_picture_lists_everything_there_is_to_draw() {
    let mut game = start(&key_and_door().join("levels/gate.bslevel"));
    wait(&mut game, 30);
    let picture = game.picture();
    let mut names: Vec<&str> = picture.models.iter().map(|m| m.model).collect();
    names.sort_unstable();
    let expected = [
        "door_model",
        "floor_model",
        "gate_wall_model",
        "gate_wall_model",
        "guard_model",
        "key_model",
        "player_model",
        "wall_model",
        "wall_model",
        "wall_model",
        "wall_model",
    ];
    assert_eq!(names, expected);
    let still: Vec<&str> = picture
        .models
        .iter()
        .filter(|m| m.pose.is_none())
        .map(|m| m.model)
        .collect();
    assert!(!still.contains(&"guard_model") && still.len() == 9);
    assert_eq!(picture.lights.len(), 1);
    assert!(picture.sun.is_some());
    // The camera script looks at the player from above and behind.
    let player = crate::support::position(&game, "Player");
    let to = (player - picture.view.eye).normalize();
    assert!(to.distance(picture.view.forward) < 1e-3);
    assert_eq!(game.world().screen().text("clock").unwrap().text, "40");
    let (paint, _) = game.world().screen().paint();
    assert!(paint.quads.len() >= 2, "two digits");
}

#[test]
fn scripts_blend_from_standing_to_walking() {
    let mut game = start(&key_and_door().join("levels/gate.bslevel"));
    wait(&mut game, 20);
    let player = game.world().find_by_name("Player").unwrap();
    let clip = |game: &game_runtime::world::Game| {
        game.world()
            .animation(player)
            .unwrap()
            .clip()
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(clip(&game), "idle");
    stick(&mut game, 0.0, -1.0);
    wait(&mut game, 2);
    assert_eq!(clip(&game), "walk");
    let joints = |game: &game_runtime::world::Game| {
        let animation = game.world().animation(player).unwrap();
        animation.shown(1.0).joints
    };
    let early = joints(&game);
    wait(&mut game, 20);
    let later = joints(&game);
    assert_eq!(early.len(), 7);
    let turned = |joint: usize| (early[joint][1][1] - later[joint][1][1]).abs();
    assert!(
        turned(5) > 0.02 && turned(2) < 0.01,
        "{} {}",
        turned(5),
        turned(2)
    );

    // A clip that is not there says which ones are.
    let request = AnimationRequest {
        clip: Some("swim".into()),
        looping: true,
        speed: 1.0,
        blend: 0.0,
        everyone: true,
    };
    let error = game
        .world_mut()
        .play_animation(player, request)
        .unwrap_err();
    assert!(
        error.contains("swim") && error.contains("`walk`"),
        "{error}"
    );
}

#[test]
fn text_models_are_the_same_as_binary_ones() {
    // Takes a binary file apart: a length, `glTF`, two lengths with names, and what they hold.
    let glb = fs::read(key_and_door().join("models/player.glb")).unwrap();
    let length = |at: usize| u32::from_le_bytes(glb[at..at + 4].try_into().unwrap()) as usize;
    let json = std::str::from_utf8(&glb[20..20 + length(12)]).unwrap();
    let data = &glb[28 + length(12)..];
    let with_file = json.replace("\"buffers\":[{", "\"buffers\":[{\"uri\":\"player.bin\",");
    assert_ne!(with_file, json);
    let model = Model::new(with_file.into_bytes(), |uri| {
        assert_eq!(uri, "player.bin");
        Ok(data.to_vec())
    });
    let (model, whole) = (
        model.unwrap(),
        Model::new(glb.clone(), |_| unreachable!()).unwrap(),
    );
    assert!(whole.solid.triangles().indices.len() > 500);
    assert_eq!(model.solid, whole.solid);
    assert!(model.rig.is_some());

    // A buffer inside the text.
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../platform/animation-core/tests/fixtures/rigged_biped.gltf");
    let model = Model::new(fs::read(path).unwrap(), |uri| Err(uri.into())).unwrap();
    assert!(
        model.solid.triangles().indices.is_empty(),
        "it is a skeleton only"
    );
}

#[test]
fn sounds_of_the_game_can_be_heard_where_they_are() {
    let folder = Folder::new("hearing");
    folder.write(
        "hum.wav",
        &fs::read(key_and_door().join("sounds/door_open.wav")).unwrap(),
    );
    let level = folder.level(
        "hearing",
        &[("hum", "hum.wav")],
        "entity 1 \"Camera\"\n  camera fov 60 near 0.1 far 100\n\
         entity 2 \"Radio\"\n  position 4 0 0\n  sound hum volume 1 range 20 loop autoplay\n\
         entity 3 \"Far radio\"\n  position 0 0 -60\n  sound hum volume 1 range 20 loop autoplay\n",
    );
    let mut game = start(&level);
    let mut speaker = Speaker::new(AudioEngine::new_offline(EngineConfig::default()));
    let mut sides = [0.0_f64; 2];
    for _ in 0..90 {
        game.frame(STEP).unwrap();
        let view = game.picture().view;
        assert_eq!(speaker.play(&mut game, &view), [""; 0]);
        let engine = speaker.engine_mut().unwrap();
        let frames = engine.sample_rate() as usize / 60;
        for frame in engine.render_frames(frames).unwrap().chunks(2) {
            sides[0] += f64::from(frame[0]).powi(2);
            sides[1] += f64::from(frame[1]).powi(2);
        }
    }
    // The radio stands to the right of a camera that looks north.
    assert!(sides[1] > 0.1 && sides[1] > 4.0 * sides[0], "{sides:?}");

    let radio = game.world().find_by_name("Radio").unwrap();
    game.world_mut().destroy(radio);
    let sounds = game.take_sounds();
    assert!(
        matches!(sounds.as_slice(), [SoundCommand::Stop(_)]),
        "{sounds:?}"
    );
}

#[test]
fn sounds_of_a_world_in_parts_are_read_when_they_are_heard() {
    let folder = Folder::new("hearing_parts");
    let sound = fs::read(key_and_door().join("sounds/door_open.wav")).unwrap();
    folder.write("hum.wav", &sound);
    folder.write("bad.wav", &sound);
    let level = folder.level(
        "hearing",
        &[("hum", "hum.wav"), ("bad", "bad.wav")],
        "world\n  size 1000 100 1000\n  parts 16 reach 48\n\
         entity 1 \"Camera\"\n  always\n  camera fov 60 near 0.1 far 100\n\
         entity 2 \"Radio\"\n  position 4 0 0\n  sound hum volume 1 range 20 loop autoplay\n\
         entity 3 \"Broken\"\n  position 4 0 0\n  sound bad volume 1 range 20 loop autoplay\n\
         entity 4 \"Far\"\n  position 400 0 0\n  sound bad volume 1 range 20 loop autoplay\n",
    );
    folder.write("bad.wav", &vec![0; sound.len()]);
    let mut game = start(&level);
    let mut speaker = Speaker::new(AudioEngine::new_offline(EngineConfig::default()));
    let (mut loud, mut problems) = (0.0_f64, Vec::new());
    // It is read beside the game, so it takes as long as it takes.
    for _ in 0..500 {
        game.frame(STEP).unwrap();
        let view = game.picture().view;
        problems.extend(speaker.play(&mut game, &view));
        let engine = speaker.engine_mut().unwrap();
        let frames = engine.sample_rate() as usize / 60;
        let heard = engine.render_frames(frames).unwrap();
        loud += heard.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
        if loud > 0.1 && !problems.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(loud > 0.1, "{loud}");
    assert_eq!(problems.len(), 1, "it is reported once: {problems:?}");
    assert!(problems[0].contains("bad"), "{problems:?}");
}

/// Draws the example on the GPU. `FORGE_WORLD_PICTURE` names a folder to keep the images in.
#[test]
fn the_gpu_draws_the_example() {
    let mut game = start(&key_and_door().join("levels/gate.bslevel"));
    let mut capture = SceneCapture::new().unwrap();
    let mut show = Show::default();
    let mut overlay = Overlay::default();
    let (width, height) = (960, 540);
    game.set_window(width as usize, height as usize);
    let mut draw = |game: &game_runtime::world::Game, name: &str| {
        show.sync(game, capture.renderer_mut()).unwrap();
        let notes = show.take_notes();
        assert!(notes.is_empty(), "{notes:?}");
        let picture = game.picture();
        let ctx = capture.renderer().context().clone();
        let format = capture.format();
        let image = show
            .frame(&picture, 0.0, |frame| {
                // Every one has a name of its own by which the renderer follows it.
                let keys: BTreeSet<u64> = frame.models.iter().map(|model| model.key).collect();
                assert!(keys.len() == picture.models.len() && !keys.contains(&0));
                capture.capture_with(frame, width, height, |image, size| {
                    overlay.draw(game, &ctx, format, image, size)
                })
            })
            .unwrap();
        if let Some(folder) = std::env::var_os("FORGE_WORLD_PICTURE") {
            let mut data = format!("P6 {width} {height} 255\n").into_bytes();
            data.extend(image.rgba.chunks(4).flat_map(|pixel| &pixel[..3]));
            fs::write(Path::new(&folder).join(format!("{name}.ppm")), data).unwrap();
        }
        image
    };
    wait(&mut game, 30);
    let standing = draw(&game, "start");
    // The player wears blue and stands in the middle of the picture.
    let blue = (440..520)
        .flat_map(|x| (200..340).map(move |y| (x, y)))
        .filter(|(x, y)| {
            let [r, _, b] = standing.pixel(*x, *y);
            b > 60 && u32::from(b) > 2 * u32::from(r)
        });
    assert!(blue.count() > 200);
    // White numbers of the clock.
    let white = |x: u32, y: u32| standing.pixel(x, y).iter().all(|c| *c > 240);
    let clock = (440..540).flat_map(|x| (0..60).map(move |y| (x, y)));
    assert!(clock.filter(|(x, y)| white(*x, *y)).count() > 30);

    stick(&mut game, -1.0, -0.6);
    wait(&mut game, 100);
    let walking = draw(&game, "walking");
    assert_ne!(standing.rgba, walking.rgba);
    stick(&mut game, 0.0, 0.0);
}

#[test]
fn models_that_come_beside_the_frames_look_like_those_that_were_waited_for() {
    let folder = key_and_door();
    let path = folder.join("levels/gate.bslevel");
    let mut game = start(&path);
    wait(&mut game, 30);
    let (width, height) = (320, 180);
    game.set_window(width as usize, height as usize);
    let level = LevelDocument::load_from_path(&path).unwrap();
    let models = level.assets.iter();
    let models = models.filter(|(_, asset)| asset.kind == AssetKind::Model);
    let models: Vec<(&str, Arc<Model>)> = models
        .map(|(name, asset)| {
            let data = fs::read(folder.join(&asset.path)).unwrap();
            let model = Model::new(data, |uri| Err(uri.into())).unwrap();
            (name.as_str(), Arc::new(model))
        })
        .collect();
    assert!(models.len() >= 7);
    let all = || models.iter().map(|(name, model)| (*name, model));
    let look = |ready: &dyn Fn(&mut Show, &mut SceneCapture)| {
        let mut capture = SceneCapture::new().unwrap();
        let mut show = Show::default();
        ready(&mut show, &mut capture);
        assert!(!show.waits_for_models());
        let notes = show.take_notes();
        assert!(notes.is_empty(), "{notes:?}");
        show.frame(&game.picture(), 0.0, |frame| {
            assert_eq!(frame.models.len(), game.picture().models.len());
            capture.capture_with(frame, width, height, |_, _| Ok(()))
        })
        .unwrap()
        .rgba
    };
    let waited = look(&|show, capture| {
        assert!(show.set_models(all(), capture.renderer_mut()).is_empty());
    });
    let came = look(&|show, capture| {
        show.bring_models(all(), capture.renderer_mut());
        let start = Instant::now();
        while show.waits_for_models() {
            assert!(start.elapsed() < Duration::from_secs(60), "they never come");
            std::thread::sleep(Duration::from_millis(1));
            show.bring_models(all(), capture.renderer_mut());
        }
    });
    assert!(waited == came, "another picture");
    // Whoever cannot wait any longer has them at once.
    let hurried = look(&|show, capture| {
        show.bring_models(all(), capture.renderer_mut());
        assert!(show.set_models(all(), capture.renderer_mut()).is_empty());
    });
    assert!(waited == hurried, "another picture");
}

/// An editor keeps the list of models while only the eye moves.
#[test]
fn models_that_are_kept_are_drawn_like_those_of_a_picture() {
    let folder = key_and_door();
    let mut game = start(&folder.join("levels/gate.bslevel"));
    wait(&mut game, 30);
    let mut captures = [(); 2].map(|()| (Show::default(), SceneCapture::new().unwrap()));
    for (show, capture) in &mut captures {
        show.sync(&game, capture.renderer_mut()).unwrap();
    }
    let [(each, _), (kept, _)] = &mut captures;
    let mut seen = BTreeSet::new();
    let mut same = |picture: &Picture<'_>, changed: bool| {
        if changed {
            kept.keep_models(&picture.models);
        }
        let wanted = each.frame(picture, 0.0, |frame| format!("{:#?}", frame.models));
        let given = kept.frame_kept(picture, 0.0, |frame| format!("{:#?}", frame.models));
        assert!(wanted == given, "{wanted}\n{given}");
        seen.insert(wanted);
    };
    stick(&mut game, 1.0, 0.0);
    for _ in 0..20 {
        wait(&mut game, 1);
        same(&game.picture(), true);
    }
    // Then nothing changes any more, until that counts as standing still.
    let mut picture = game.picture();
    picture
        .models
        .iter_mut()
        .for_each(|shown| shown.pose = None);
    for frame in 0..70 {
        same(&picture, frame == 0);
    }
    assert!(seen.len() > 20, "{}", seen.len());
    // Moving one is as good as giving them all again.
    for frame in 0..8 {
        let one = &mut picture.models[1];
        one.place[0][3] += if frame < 3 { 0.25 } else { 0.0 };
        let moved = [(one.entity, one.place)];
        kept.move_kept(&moved);
        let wanted = each.frame(&picture, 0.0, |frame| format!("{:#?}", frame.models));
        let given = kept.frame_kept(&picture, 0.0, |frame| format!("{:#?}", frame.models));
        assert!(wanted == given, "{wanted}\n{given}");
    }
}
