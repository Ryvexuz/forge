//! Lights, colours, effects and things that are not seen, as scripts change them.

use std::collections::BTreeSet;

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, Saves, Show, ShownLight, ShownModel};
use game_script::{Event, GameHost as _, LogLevel};
use gpu::scene::SceneCapture;
use live_link::level_document::LightKind;

use crate::effects::{FILES, count, files};
use crate::net::{pairs, write_scripts};
use crate::support::{Folder, cube, start, wait};

/// A post with a lamp and a fire that hang on it, and a script that does what events say.
pub const POST: &str = "entity 1 \"Post\"\n  model cube\n  collider box 1 1 1 static\n  script post\n\
    entity 2 \"Lamp\"\n  parent 1\n  position 0 2 0\n  light point 6 color 1 0.5 0 intensity 2\n\
    entity 3 \"Fire\"\n  parent 1\n  position 0 1 0\n  effect fire amount 0.5\n";

pub const SCRIPT: &str = r#"
    local lamp, fire = world.find("Lamp"), world.find("Fire")
    local own = nil
    function on_event(name)
        if name == "red" then
            lamp:set_light({ color = vector.create(1, 0, 0), intensity = 3 })
            lamp:set_light({ range = 9 })
            entity:set_tint(vector.create(0.5, 0.5, 1))
            entity:set_glow(vector.create(4, 0, 0))
        end
        if name == "dark" then entity:set_tint(vector.create(1, 1, 0.2)) end
        if name == "off" then
            lamp:set_light({ on = false })
            fire:set_effect({ on = false })
        end
        if name == "usual" then
            lamp:set_light()
            fire:set_effect()
            entity:set_tint()
            entity:set_glow()
        end
        if name == "hide" then entity.visible = false end
        if name == "show" then entity.visible = true end
        if name == "hold" then world.find("Box"):attach_to(entity) end
        if name == "let go" then world.find("Box"):detach() end
        if name == "play" then own = effects.play("fire", { at = vector.create(9, 5, 0), amount = 0.5 }) end
        if name == "more" then effects.change(own, { amount = 1, tint = vector.create(0, 1, 0) }) end
        if name == "say" then
            local light = lamp:light()
            print(entity.visible, lamp.visible, light.on, light.color, light.intensity, light.range)
        end
        if name == "wrong" then
            for _, wrong in {
                function() entity:set_light({ on = true }) end,
                function() lamp:set_tint(vector.one) end,
                function() lamp:set_effect({ on = true }) end,
            } do
                print(select(2, pcall(wrong)))
            end
        end
    end
"#;

pub fn build(folder: &Folder) -> std::path::PathBuf {
    build_with(folder, "")
}

/// The post, and `more` of the level.
fn build_with(folder: &Folder, more: &str) -> std::path::PathBuf {
    files(folder);
    folder.write("cube.glb", &cube(6));
    let mut assets = write_scripts(folder, &[("post", SCRIPT)]);
    assets.extend(FILES.map(|(name, path)| (name.to_owned(), path.to_owned())));
    assets.push(("cube".to_owned(), "cube.glb".to_owned()));
    let body = format!("world\n  gravity 0 -9.81 0\n  remember\n{POST}{more}");
    folder.level("post", &pairs(&assets), &body)
}

pub fn say(game: &mut Game, name: &str) {
    let event = Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(Some(1), event);
}

/// Colour with strength, and range.
pub fn lamp(game: &Game) -> Option<(Vec3, f32)> {
    let picture = game.picture();
    let lamp = |light: &ShownLight| (light.entity == Some(2)).then_some((light.color, light.kind));
    picture.lights.iter().find_map(lamp).map(|(color, kind)| {
        let LightKind::Point { range } = kind else {
            panic!("{kind:?}");
        };
        (color, range)
    })
}

/// Tint and glow.
pub fn colors(game: &Game) -> Option<([f32; 3], [f32; 3])> {
    let picture = game.picture();
    let post = |model: &&ShownModel| model.entity == 1;
    let post = picture.models.iter().find(post);
    post.map(|model| (model.tint, model.glow))
}

pub const RED: (Vec3, f32) = (Vec3::new(3.0, 0.0, 0.0), 9.0);
pub const USUAL: (Vec3, f32) = (Vec3::new(2.0, 1.0, 0.0), 6.0);
pub const TINTED: ([f32; 3], [f32; 3]) = ([0.5, 0.5, 1.0], [4.0, 0.0, 0.0]);
pub const PLAIN: ([f32; 3], [f32; 3]) = ([1.0; 3], [0.0; 3]);

#[test]
fn lights_colours_and_effects_change_and_go_back() {
    let folder = Folder::new("looks-change");
    let mut game = start(&build(&folder));
    wait(&mut game, 90);
    assert_eq!((lamp(&game), colors(&game)), (Some(USUAL), Some(PLAIN)));
    // Half of 60 per second, and each lives for one.
    assert!((28..=31).contains(&count(&game, "sparks")));

    say(&mut game, "red");
    say(&mut game, "say");
    wait(&mut game, 2);
    assert_eq!((lamp(&game), colors(&game)), (Some(RED), Some(TINTED)));
    say(&mut game, "off");
    say(&mut game, "say");
    say(&mut game, "wrong");
    wait(&mut game, 70);
    assert_eq!((lamp(&game), count(&game, "sparks")), (None, 0));
    say(&mut game, "usual");
    wait(&mut game, 70);
    assert_eq!((lamp(&game), colors(&game)), (Some(USUAL), Some(PLAIN)));
    assert!((28..=31).contains(&count(&game, "sparks")));

    let log = game.world_mut().take_log().into_iter();
    let lines = log.filter(|(level, _)| *level == LogLevel::Info);
    let lines: Vec<String> = lines
        .map(|(_, line)| line.split_once(": ").unwrap().1.to_owned())
        .collect();
    assert_eq!(
        lines[..2],
        ["true true true 1, 0, 0 3 9", "true true false 1, 0, 0 3 9"]
    );
    for (line, what) in lines[2..].iter().zip([
        "`Post` has no light",
        "`Lamp` has no model",
        "`Lamp` has no effect of its own",
    ]) {
        assert!(line.contains(what), "{line}");
    }
    assert_eq!(lines.len(), 5);
}

#[test]
fn what_is_hidden_hides_all_that_hangs_on_it() {
    let folder = Folder::new("looks-hide");
    let mut game = start(&build(&folder));
    wait(&mut game, 60);
    say(&mut game, "hide");
    say(&mut game, "say");
    wait(&mut game, 2);
    let picture = game.picture();
    let empty = (
        picture.models.len(),
        picture.lights.len(),
        picture.effects.len(),
    );
    assert_eq!(empty, (0, 0, 0));
    let log = game.world_mut().take_log();
    assert!(
        log[0].1.ends_with("false true true 1, 0.5, 0 2 6"),
        "{log:?}"
    );
    // It is still there.
    let ray = game_script::Ray {
        origin: Vec3::new(0.0, 5.0, 0.0),
        direction: Vec3::Y * -1.0,
        max_distance: 10.0,
        ignore: None,
    };
    assert_eq!(game.world().raycast(ray).map(|hit| hit.entity), Some(1));
    say(&mut game, "show");
    wait(&mut game, 2);
    assert_eq!((lamp(&game), colors(&game)), (Some(USUAL), Some(PLAIN)));
    // It went on burning.
    assert!(count(&game, "sparks") > 25);
}

#[test]
fn what_the_level_hides_is_there_when_a_script_shows_it() {
    let folder = Folder::new("looks-hidden");
    let level = build_with(&folder, "");
    let text = std::fs::read_to_string(&level).unwrap();
    let text = text.replace("  script post\n", "  script post\n  hidden\n");
    std::fs::write(&level, text).unwrap();
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        Game::new(Project::open(&level).unwrap(), options).unwrap()
    };
    let shown = |game: &Game| {
        // The sparks shine as well once there are some.
        (game.picture().models.len(), lamp(game))
    };
    let mut game = play();
    wait(&mut game, 2);
    say(&mut game, "say");
    // To hide it once more changes nothing.
    say(&mut game, "hide");
    wait(&mut game, 2);
    assert!(game.picture().lights.is_empty());
    assert_eq!(shown(&game), (0, None));
    let log = game.world_mut().take_log();
    assert!(
        log[0].1.ends_with("false true true 1, 0.5, 0 2 6"),
        "{log:?}"
    );
    say(&mut game, "show");
    say(&mut game, "say");
    wait(&mut game, 2);
    assert_eq!(shown(&game), (1, Some(USUAL)));
    let log = game.world_mut().take_log();
    assert!(log[0].1.contains("true true true"), "{log:?}");
    // The level remembers that it is shown now.
    game.save().unwrap();
    drop(game);
    let mut game = play();
    wait(&mut game, 2);
    assert_eq!(shown(&game), (1, Some(USUAL)));
    say(&mut game, "hide");
    wait(&mut game, 2);
    assert_eq!(shown(&game), (0, None));
}

#[test]
fn what_is_held_by_something_hidden_is_hidden() {
    let folder = Folder::new("looks-held");
    let more = "entity 4 \"Box\"\n  model cube\n  position 5 0 0\n\
        entity 5 \"Lid\"\n  parent 4\n  model cube\n  position 0 1 0\n";
    let mut game = start(&build_with(&folder, more));
    let shown = |game: &Game| -> BTreeSet<u64> {
        let picture = game.picture();
        picture.models.iter().map(|model| model.entity).collect()
    };
    let these = BTreeSet::from([4, 5]);
    wait(&mut game, 2);
    say(&mut game, "hide");
    wait(&mut game, 2);
    assert_eq!(shown(&game), these);
    // With what hangs on it.
    say(&mut game, "hold");
    wait(&mut game, 2);
    assert_eq!(shown(&game), BTreeSet::new());
    say(&mut game, "let go");
    wait(&mut game, 2);
    assert_eq!(shown(&game), these);
    say(&mut game, "hold");
    say(&mut game, "show");
    wait(&mut game, 2);
    assert_eq!(shown(&game), BTreeSet::from([1, 4, 5]));
}

#[test]
fn a_running_effect_changes() {
    let folder = Folder::new("looks-effect");
    let mut game = start(&build(&folder));
    say(&mut game, "off");
    say(&mut game, "play");
    wait(&mut game, 90);
    assert!((28..=31).contains(&count(&game, "sparks")));
    say(&mut game, "more");
    wait(&mut game, 70);
    let burning = count(&game, "sparks");
    assert!((57..=62).contains(&burning), "{burning}");
    let picture = game.picture();
    let tints: Vec<_> = picture
        .effects
        .iter()
        .map(|e| e.running.tuning.tint)
        .collect();
    assert!(tints.contains(&[0.0, 1.0, 0.0, 1.0]), "{tints:?}");
}

#[test]
fn looks_are_in_saved_games() {
    let folder = Folder::new("looks-saved");
    let level = build(&folder);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        wait(&mut game, 5);
        game
    };
    let mut game = play();
    say(&mut game, "red");
    wait(&mut game, 5);
    game.save().unwrap();
    drop(game);
    let mut game = play();
    assert_eq!((lamp(&game), colors(&game)), (Some(RED), Some(TINTED)));
    say(&mut game, "hide");
    wait(&mut game, 5);
    game.save().unwrap();
    drop(game);
    assert_eq!(colors(&play()), None);
}

/// Draws the post on the GPU as scripts change it.
#[test]
fn the_gpu_draws_tints_and_glows() {
    let folder = Folder::new("looks-drawn");
    let path = build(&folder);
    let level = std::fs::read_to_string(&path).unwrap();
    let camera = "entity 9 \"Eye\"\n  position 0 0.5 6\n  camera fov 40 near 0.1 far 100\n";
    // The script turns the fire and the lamp off, which would change the picture themselves.
    std::fs::write(&path, level + camera).unwrap();
    let mut game = start(&path);
    let (width, height) = (320, 240);
    game.set_window(width as usize, height as usize);
    let mut capture = SceneCapture::new().unwrap();
    let mut show = Show::default();
    let mut middle = |game: &Game| {
        show.sync(game, capture.renderer_mut()).unwrap();
        let image = show
            .frame(&game.picture(), 0.0, |frame| {
                capture.capture_with(frame, width, height, |_, _| Ok(()))
            })
            .unwrap();
        // The picture of the fire is only a name in these files.
        let notes = show.take_notes();
        assert!(
            notes.iter().all(|note| note.contains("`spark`")),
            "{notes:?}"
        );
        image.pixel(width / 2, height / 2 + 20)
    };
    say(&mut game, "off");
    wait(&mut game, 2);
    let usual = middle(&game);
    say(&mut game, "red");
    say(&mut game, "off");
    wait(&mut game, 2);
    let red = middle(&game);
    assert!(red[0] > usual[0].saturating_add(60), "{usual:?} {red:?}");
    say(&mut game, "usual");
    say(&mut game, "off");
    wait(&mut game, 2);
    let back = middle(&game);
    // The cube is blue.
    say(&mut game, "dark");
    wait(&mut game, 2);
    let dark = middle(&game);
    assert!(usual[2] > dark[2] + 60, "{usual:?} {dark:?}");
    assert!(
        back.iter().zip(usual).all(|(a, b)| a.abs_diff(b) < 4),
        "{usual:?} {back:?}"
    );
}

/// A camera that scripts and a cutscene focus, also for those who join and after a while away.
#[test]
fn scripts_change_what_a_camera_sees() {
    let folder = Folder::new("looks-camera");
    let script = r#"
        function on_event(name)
            if name == "near" then entity:set_camera({ focus = 2, stop = 0.1 }) entity:set_camera({ fov = 30 }) end
            if name == "sharp" then entity:set_camera({ focus = 0 }) end
            if name == "usual" then entity:set_camera() end
            local now = entity:camera()
            print(now.fov, now.focus, math.floor(now.stop * 10 + 0.5))
            if name == "wrong" then
                local _, why = pcall(function() world.find("Box"):set_camera({ fov = 3 }) end)
                print(string.match(tostring(why), "`Box`[^\n]*"))
            end
        end
    "#;
    let assets = write_scripts(&folder, &[("eye", script)]);
    let body = "world\n  remember\nentity 1 \"Eye\"\n  camera fov 50 focus 6 stop 4 blades 5\n  script eye\n\
                entity 2 \"Box\"\n  position 0 0 -3\n";
    let level = folder.level("camera", &pairs(&assets), body);
    let mut game = start(&level);
    wait(&mut game, 2);
    let mut say = |name: &str| {
        let event = Event {
            name: name.to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        };
        game.send_event(None, event);
        wait(&mut game, 2);
        let view = game.picture().view;
        let focus = view
            .focus
            .map(|focus| (focus.distance, focus.stop, focus.blades));
        (view.fov_y.to_degrees().round(), focus)
    };
    assert_eq!(say("look"), (50.0, Some((6.0, 4.0, 5))));
    // No lens is as wide open as that.
    assert_eq!(say("near"), (30.0, Some((2.0, 0.7, 5))));
    assert_eq!(say("sharp"), (30.0, None));
    assert_eq!(say("usual"), (50.0, Some((6.0, 4.0, 5))));
    say("wrong");
    assert_eq!(
        crate::net::printed(&mut game),
        [
            "50 6 40",
            "30 2 7",
            "30 0 7",
            "50 6 40",
            "50 6 40",
            "`Box` has no camera"
        ]
    );
}
