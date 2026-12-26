//! Cutscenes in whole games: who goes where, what the camera shows, what is heard and said, and
//! how everything is afterwards.

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Overlay, Project, STEP, Saves, Show, SoundCommand};
use game_script::{CarryHost as _, EntityId, GameHost as _, SequenceHost as _};
use gpu::scene::SceneCapture;
use live_link::level_document::{Asset, AssetKind};

use crate::carry::{at_arm, drawn, near};
use crate::limp::{self, GUY};
use crate::parts::{WALKER, plates, walk};
use crate::support::{Folder, copy_folder, cube, key_and_door, position, start, step, wait};

const FLOOR: &str = "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 200 1 200 static\n";

/// Begins and ends cutscenes, and says what it hears.
pub const DIRECTOR: &str = r#"
function on_event(name, data)
    if name == "play" then entity:play_sequence()
    elseif name == "half" then entity:play_sequence({ from = 1, speed = 0.5 })
    elseif name == "back" then entity:play_sequence({ from = 2, speed = -1 })
    elseif name == "stop" then entity:stop_sequence()
    elseif name == "skip" then entity:stop_sequence({ finish = true })
    elseif name == "seek" then entity.sequence_time = 1.5
    elseif name == "pause" then entity.sequence_speed = 0
    elseif name == "on" then entity.sequence_speed = 1
    elseif name == "slow" then entity.sequence_speed = 0.5
    elseif name == "wrong" then
        print(pcall(entity.play_sequence, entity, { sequence = "none" }))
        print(pcall(entity.play_sequence, entity, { roles = { Nobody = entity } }))
        print(pcall(entity.play_sequence, entity, { speeed = 1 }))
        print(entity.sequence_time, entity.sequence_length)
    elseif name == "sequence_end" then print("end", data.sequence, data.finished)
    else print(name, entity.sequence_time) end
end
"#;

/// Says what it hears.
const LISTENS: &str = "function on_event(name) print('I hear ' .. name) end";

fn json(length: f32, ends: &str, rest: &str) -> String {
    format!(
        "{{\"format\": \"sequence\", \"version\": 1, \"length\": {length}, \"ends\": \"{ends}\", {rest}}}"
    )
}

/// Writes a level that has some sequences, named like their files.
pub fn write(folder: &Folder, scenes: &[(&str, String)], body: &str) -> std::path::PathBuf {
    let model = std::fs::read(key_and_door().join("models/player.glb")).unwrap();
    folder.write("models/figure.glb", &model);
    folder.write("models/moves.glb", &model);
    folder.write("models/cube.glb", &cube(6));
    folder.write("sounds/boots.wav", &quiet());
    let mut assets = vec![
        ("figure".to_owned(), "models/figure.glb".to_owned()),
        ("cube".to_owned(), "models/cube.glb".to_owned()),
        ("moves".to_owned(), "models/moves.glb".to_owned()),
        ("boots".to_owned(), "sounds/boots.wav".to_owned()),
    ];
    for (name, text) in [
        ("director", DIRECTOR),
        ("listens", LISTENS),
        ("walker", WALKER),
        ("rules", crate::net::RULES),
        ("hero", crate::net::HERO),
    ] {
        folder.write(&format!("{name}.luau"), text.as_bytes());
        assets.push((name.to_owned(), format!("{name}.luau")));
    }
    for (name, text) in scenes {
        folder.write(&format!("scenes/{name}.bsseq"), text.as_bytes());
        assets.push(((*name).to_owned(), format!("scenes/{name}.bsseq")));
    }
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (&**n, &**p)).collect();
    folder.level("scenes", &assets, body)
}

/// A tenth of a second of nothing as a WAV file.
fn quiet() -> Vec<u8> {
    let (rate, frames) = (48_000_u32, 4800_u32);
    let mut out = b"RIFF".to_vec();
    out.extend((36 + frames * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    out.extend([1_u16, 1].map(u16::to_le_bytes).concat());
    out.extend([rate, rate * 2].map(u32::to_le_bytes).concat());
    out.extend([2_u16, 16].map(u16::to_le_bytes).concat());
    out.extend(b"data");
    out.extend((frames * 2).to_le_bytes());
    out.resize(out.len() + frames as usize * 2, 0);
    out
}

fn game(name: &str, scenes: &[(&str, String)], body: &str) -> (Folder, Game) {
    let folder = Folder::new(&format!("scenes-{name}"));
    let mut game = start(&write(&folder, scenes, body));
    game.set_window(1280, 720);
    (folder, game)
}

fn id(game: &Game, name: &str) -> EntityId {
    game.world().find_by_name(name).unwrap()
}

fn said(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    let text = |(_, line): (_, String)| line.split_once(": ").map(|(_, text)| text.to_owned());
    log.filter_map(text).collect()
}

/// Tells the entity with the cutscene something, which it hears at the end of a step.
fn tell(game: &mut Game, to: &str, name: &str) {
    limp::tell(game, to, name);
    step(game);
}

fn time(game: &Game) -> Option<f64> {
    let now = game.world().sequence(id(game, "Scene"));
    now.map(|now| now.time)
}

/// The entity that has the cutscene, and its roles.
fn scene(roles: &[(&str, u32)]) -> String {
    let mut text = "entity 1 \"Scene\"\n  script director\n  sequence scene\n".to_owned();
    for (role, who) in roles {
        text += &format!("  role \"{role}\" {who}\n");
    }
    text
}

#[test]
fn it_moves_things_and_ends_as_it_says() {
    // Along x by 4 m in 2 s, and 3 m up at once. Its z is its own.
    let moves = r#""roles": [{ "name": "Lift",
        "position": [[[0, 0, "linear"], [2, 4]], 3, null], "turn": [null, [[0, 0, "linear"], [2, 90]], null] }]"#;
    for ends in ["back", "stay", "again"] {
        let body = format!(
            "{FLOOR}{}entity 2 \"Lift\"\n  position 1 1 -7\n  collider box 1 1 1 kinematic\n",
            scene(&[("Lift", 2)]).replace("  script", "  position 10 0 0\n  script")
        );
        let (_folder, mut game) = game(ends, &[("scene", json(2.0, ends, moves))], &body);
        wait(&mut game, 5);
        assert_eq!(position(&game, "Lift"), Vec3::new(1.0, 1.0, -7.0));
        tell(&mut game, "Scene", "play");
        step(&mut game);
        let mut last = position(&game, "Lift");
        assert!(last.x < 10.1 && (last.y - 3.0).abs() < 1e-3, "{last:?}");
        for _ in 0..100 {
            step(&mut game);
            let now = position(&game, "Lift");
            near(now - last, Vec3::new(2.0 * STEP as f32, 0.0, 0.0), 1e-4);
            last = now;
        }
        let lift = game.world().transform(id(&game, "Lift")).unwrap();
        let along = lift.rotation.rotate_vec(Vec3::Z);
        let turned = along.x.atan2(along.z).to_degrees();
        let expected = 45.0 * time(&game).unwrap() as f32;
        assert!((turned - expected).abs() < 0.1, "{turned} {expected}");
        assert!(said(&mut game).is_empty());

        wait(&mut game, 40);
        let at = position(&game, "Lift");
        match ends {
            "back" => near(at, Vec3::new(1.0, 1.0, -7.0), 1e-4),
            "stay" => near(at, Vec3::new(14.0, 3.0, -7.0), 1e-4),
            _ => near(
                at,
                Vec3::new(10.0 + 2.0 * time(&game).unwrap() as f32, 3.0, -7.0),
                1e-3,
            ),
        }
        if ends == "again" {
            assert!(said(&mut game).is_empty());
            tell(&mut game, "Scene", "stop");
            step(&mut game);
            near(position(&game, "Lift"), Vec3::new(1.0, 1.0, -7.0), 1e-4);
            assert_eq!(said(&mut game), ["end scene false"]);
        } else {
            assert_eq!(said(&mut game), ["end scene true"]);
        }
        assert_eq!(time(&game), None);
    }
}

#[test]
fn what_it_moves_carries_others_and_goes_its_own_way_afterwards() {
    let moves = r#""roles": [
        { "name": "Lift", "position": [[[0, 0], [2, 4]], null, null] },
        { "name": "Ball", "position": [null, [[0, 3], [0.9, 5]], null] },
        { "name": "Guard", "position": [null, null, [[0, 0, "linear"], [2, -4]]] }]"#;
    let body = format!(
        "{FLOOR}{}entity 2 \"Lift\"\n  position 0 0.5 0\n  collider box 3 1 3 kinematic\n\
         entity 3 \"Crate\"\n  position 0 1.2 0\n  collider box 0.4 0.4 0.4 dynamic 4\n\
         entity 4 \"Ball\"\n  position 8 0.3 0\n  collider sphere 0.3 dynamic 2\n\
         entity 5 \"Guard\"\n  position 12 0.9 0\n{GUY}",
        scene(&[("Lift", 2), ("Ball", 4), ("Guard", 5)])
    );
    let (_folder, mut game) = game("rides", &[("scene", json(2.0, "stay", moves))], &body);
    wait(&mut game, 30);
    tell(&mut game, "Scene", "play");
    wait(&mut game, 60);
    // Nothing pulls the ball down as long as it is led.
    assert!((position(&game, "Ball").y - 5.0).abs() < 1e-3);
    near(
        position(&game, "Guard"),
        Vec3::new(12.0, 0.9, -2.0 - 2.0 * STEP as f32),
        0.05,
    );
    let crate_ = position(&game, "Crate");
    assert!((crate_.x - position(&game, "Lift").x).abs() < 0.1);
    assert!(
        crate_.x > 1.5 && (crate_.y - 1.2).abs() < 0.02,
        "{crate_:?}"
    );
    wait(&mut game, 150);
    let ball = position(&game, "Ball");
    assert!((ball.y - 0.3).abs() < 0.02, "it falls again: {ball:?}");
    let crate_ = position(&game, "Crate");
    assert!((crate_.x - 4.0).abs() < 0.2 && (crate_.y - 1.2).abs() < 0.02);
    let guard = position(&game, "Guard");
    assert!((guard.y - 0.9).abs() < 0.03 && guard.z < -3.9, "{guard:?}");
}

#[test]
fn a_role_holds_on_to_a_hand_for_a_while() {
    let holds = r#""roles": [
        { "name": "Guard", "position": [[[0, 0, "linear"], [2, 4]], null, null],
          "clips": [{ "at": 0, "length": 2, "clip": "walk", "looping": true }] },
        { "name": "Sword", "position": [0.1, -0.4, 0.2],
          "holds": [{ "at": 0.5, "length": 1, "to": "Guard", "joint": "arm.r" }] }]"#;
    let body = format!(
        "{FLOOR}{}entity 2 \"Guard\"\n  position 0 0.9 0\n{GUY}\
         entity 3 \"Sword\"\n  position 5 1 5\n  model cube\n",
        scene(&[("Guard", 2), ("Sword", 3)])
    );
    let (_folder, mut game) = game("holds", &[("scene", json(2.0, "back", holds))], &body);
    wait(&mut game, 5);
    tell(&mut game, "Scene", "play");
    wait(&mut game, 20);
    let (guard, sword) = (id(&game, "Guard"), id(&game, "Sword"));
    assert_eq!(game.world().carrier(sword), None);
    near(position(&game, "Sword"), Vec3::new(0.1, -0.4, 0.2), 1e-4);
    wait(&mut game, 12);
    for _ in 0..50 {
        game.frame(STEP).unwrap();
        assert_eq!(game.world().carrier(sword), Some(guard));
        let hand = at_arm(&game, guard, Vec3::new(0.1, -0.4, 0.2));
        near(drawn(&game, sword), hand, 2e-3);
    }
    wait(&mut game, 60);
    assert_eq!(time(&game), None);
    assert_eq!(game.world().carrier(sword), None);
    near(position(&game, "Sword"), Vec3::new(5.0, 1.0, 5.0), 1e-4);
}

/// How far the right arm is turned from how it stands, in degrees.
fn arm(game: &Game, who: EntityId) -> f32 {
    let down = at_arm(game, who, Vec3::new(0.0, -0.4, 0.0)) - at_arm(game, who, Vec3::ZERO);
    down.normalize()
        .dot(Vec3::new(0.0, -1.0, 0.0))
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

#[test]
fn a_figure_plays_clips_and_goes_over_into_them_without_a_jerk() {
    // The second one is from another file.
    let clips = r#""roles": [{ "name": "Guard", "clips": [
        { "at": 0.5, "length": 1.5, "clip": "walk", "looping": true, "blend_in": 0.4 },
        { "at": 1.6, "length": 1.4, "clip": "walk", "file": "../models/moves.glb",
          "looping": true, "blend_out": 0.4 }] }]"#;
    let body = format!(
        "{FLOOR}{}entity 2 \"Guard\"\n  position 0 0.9 0\n{GUY}",
        scene(&[("Guard", 2)])
    );
    let (_folder, mut game) = game("clips", &[("scene", json(4.0, "back", clips))], &body);
    wait(&mut game, 5);
    tell(&mut game, "Scene", "play");
    let guard = id(&game, "Guard");
    let (mut still, mut swing, mut after) = (0.0_f32, 0.0_f32, 0.0_f32);
    let (mut last, mut jerk) = (arm(&game, guard), 0.0_f32);
    for n in 0..260 {
        step(&mut game);
        let now = arm(&game, guard);
        jerk = jerk.max((now - last).abs());
        last = now;
        match n {
            0..=25 => still = still.max(now),
            60..=170 => swing = swing.max(now),
            185.. => after = after.max(now),
            _ => {}
        }
    }
    assert!(swing > still + 15.0, "{still} {swing}");
    assert!((after - still).abs() < 6.0, "{still} {after}");
    assert!(jerk < 5.0, "by {jerk} degrees in a step");
    assert!(said(&mut game).is_empty() || time(&game).is_none());
}

#[test]
fn values_change_and_come_back() {
    let values = r#""roles": [{ "name": "Lamp", "values": [
        { "of": "light.intensity", "parts": [[[0, 0, "linear"], [2, 8]]] },
        { "of": "light.color", "parts": [1, 0, [[0, 1, "linear"], [2, 0]]] },
        { "of": "property.heat", "parts": [[[0, 10, "linear"], [2, 30]]] },
        { "of": "property.new", "parts": [5] }] }]"#;
    let body = format!(
        "{FLOOR}{}entity 2 \"Lamp\"\n  position 0 3 0\n  light point 9 color 0.5 0.5 0.5 intensity 2\n  property heat number 7\n",
        scene(&[("Lamp", 2)])
    );
    let light = |game: &Game| game.picture().lights[0].color.to_array();
    let property = |game: &Game, key: &str| {
        let value = game.world().property(id(game, "Lamp"), key);
        value.map(|value| match value {
            game_script::ScriptValue::Number(number) => number,
            other => panic!("{other:?}"),
        })
    };
    for ends in ["back", "stay"] {
        let name = format!("values-{ends}");
        let (_folder, mut game) = game(&name, &[("scene", json(2.0, ends, values))], &body);
        wait(&mut game, 2);
        assert_eq!(light(&game), [1.0, 1.0, 1.0]);
        tell(&mut game, "Scene", "play");
        wait(&mut game, 60);
        let [r, g, b] = light(&game);
        assert!((r - 4.0).abs() < 0.05 && g == 0.0 && (b - 2.0).abs() < 0.05);
        assert!((property(&game, "heat").unwrap() - 20.0).abs() < 0.2);
        assert_eq!(property(&game, "new"), Some(5.0));
        wait(&mut game, 70);
        if ends == "back" {
            assert_eq!(light(&game), [1.0, 1.0, 1.0]);
            assert_eq!(property(&game, "heat"), Some(7.0));
            assert_eq!(property(&game, "new"), None);
        } else {
            assert_eq!(light(&game), [8.0, 0.0, 0.0]);
            assert_eq!(property(&game, "heat"), Some(30.0));
        }
    }
}

#[test]
fn looks_change_over_those_of_scripts_and_what_stays_is_saved() {
    let values = r#""roles": [{ "name": "Lamp", "values": [
        { "of": "visible", "parts": [[[0, 1, "hold"], [1, 0]]] },
        { "of": "tint", "parts": [1, 0.5, 0] },
        { "of": "light.intensity", "parts": [[[0, 0, "linear"], [2, 8]]] }] }]"#;
    let lamp = "function start() entity:set_light({ intensity = 3 }) end\nfunction on_return() end\n\
                function on_event() entity:set_light({ intensity = 5 }) end";
    for ends in ["back", "stay"] {
        let folder = Folder::new(&format!("scenes-looks-{ends}"));
        folder.write("lamp.luau", lamp.as_bytes());
        let body = format!(
            "world\n  remember\n{FLOOR}{}entity 2 \"Lamp\"\n  position 0 3 0\n  model cube\n  \
             light point 9 color 1 1 1 intensity 2\n  script lamp\n",
            scene(&[("Lamp", 2)])
        );
        let level = write(&folder, &[("scene", json(2.0, ends, values))], &body);
        // The script is one more asset.
        let asset = Asset::from_file(&folder.0, AssetKind::Script, "lamp.luau").unwrap();
        let text = std::fs::read_to_string(&level).unwrap();
        let new = format!(
            "asset lamp script \"lamp.luau\"\n  sha256 {}\n  bytes {}\nasset figure ",
            asset.sha256, asset.bytes
        );
        std::fs::write(&level, text.replacen("asset figure ", &new, 1)).unwrap();
        let data = folder.0.join("data");
        let play = || {
            let options = GameOptions {
                saves: Saves::open(&data, "one").unwrap(),
                ..GameOptions::default()
            };
            Game::new(Project::open(&level).unwrap(), options).unwrap()
        };
        let look = |game: &Game| {
            let picture = game.picture();
            let shown = picture.models.iter().find(|model| model.entity == 2);
            let light = picture.lights.first().map(|light| light.color.x);
            (shown.map(|model| model.tint), light)
        };
        let mut game = play();
        wait(&mut game, 2);
        assert_eq!(look(&game), (Some([1.0; 3]), Some(3.0)));
        tell(&mut game, "Scene", "play");
        wait(&mut game, 30);
        let (tint, light) = look(&game);
        assert_eq!(tint, Some([1.0, 0.5, 0.0]));
        assert!((light.unwrap() - 2.0).abs() < 0.1, "{light:?}");
        // The script goes on below it.
        tell(&mut game, "Lamp", "more");
        let light = look(&game).1.unwrap();
        assert!((light - 2.0).abs() < 0.2, "{light}");
        wait(&mut game, 40);
        assert_eq!(look(&game), (None, None), "nobody sees it");
        wait(&mut game, 60);
        let expected = match ends {
            "back" => (Some([1.0; 3]), Some(5.0)),
            _ => (None, None),
        };
        assert_eq!(look(&game), expected);
        game.save().unwrap();
        drop(game);
        let mut game = play();
        wait(&mut game, 2);
        assert_eq!(look(&game), expected, "after a while away");
    }
}

/// Three cameras: one high above, one that is somewhere else at once in the middle of its time, and one
/// that the picture goes over to.
fn cameras(name: &str) -> (Folder, Game) {
    let cuts = r#""roles": [
        { "name": "A", "position": [0, 2, [[0, 10, "linear"], [1, 9, "hold"], [1.5, -20, "linear"], [2, -21]]] },
        { "name": "B", "position": [20, 2, 0] }],
        "cuts": [{ "at": 0.2, "camera": "A" }, { "at": 2, "camera": "B", "blend": 1 }, { "at": 3.5 }]"#;
    let body = format!(
        "{FLOOR}{}entity 2 \"A\"\n  camera fov 40 near 0.1 far 100\n\
         entity 3 \"B\"\nentity 4 \"Eye\"\n  position 0 50 0\n  camera fov 60 near 0.1 far 500 active\n",
        scene(&[("A", 2), ("B", 3)])
    );
    game(name, &[("scene", json(4.0, "back", cuts))], &body)
}

/// What has added up in a picture must not be seen after a cut, and has to stay for all else.
#[test]
fn the_renderer_hears_of_every_cut() {
    let (_folder, mut game) = cameras("heard");
    let mut show = Show::default();
    let mut cut = |game: &Game| show.frame(&game.picture(), 0.0, |frame| frame.cut);
    wait(&mut game, 2);
    assert!(!cut(&game), "there is nothing before the first");
    tell(&mut game, "Scene", "play");
    step(&mut game);
    let mut cuts = Vec::new();
    let mut last = 0.0;
    for _ in 0..600 {
        game.frame(1.0 / 144.0).unwrap();
        let now = time(&game).unwrap_or(4.0);
        if cut(&game) {
            cuts.push((last, now));
        }
        last = now;
    }
    // Going over to B at 2 is none.
    assert_eq!(cuts.len(), 3, "{cuts:?}");
    for ((before, after), at) in cuts.into_iter().zip([0.2, 1.5, 3.5]) {
        assert!(
            before < at + 1e-6 && after > at - 1e-6 && after < at + 0.05,
            "{at}: {before} {after}"
        );
    }
    let level = game.level_name().to_owned();
    game.start_level(&level).unwrap();
    assert!(cut(&game), "the level starts over");
    step(&mut game);
    assert!(!cut(&game));
}

#[test]
fn the_camera_cuts_at_once_and_goes_over_where_it_says() {
    let (_folder, mut game) = cameras("cuts");
    wait(&mut game, 2);
    assert_eq!(game.picture().view.eye, Vec3::new(0.0, 50.0, 0.0));
    tell(&mut game, "Scene", "play");
    step(&mut game);
    let mut seen = Vec::new();
    // Pictures between the steps too.
    for _ in 0..600 {
        game.frame(1.0 / 144.0).unwrap();
        let view = game.picture().view;
        seen.push((time(&game), view.eye, view.fov_y.to_degrees()));
    }
    let at = |from: f64, to: f64| {
        let inside = move |t: &Option<f64>| t.is_some_and(|t| t > from && t < to);
        let some: Vec<_> = seen.iter().filter(|(t, ..)| inside(t)).collect();
        assert!(!some.is_empty());
        some
    };
    for (_, eye, _) in at(0.05, 0.2) {
        assert_eq!(*eye, Vec3::new(0.0, 50.0, 0.0));
    }
    for (_, eye, fov) in at(0.22, 1.99) {
        // Never on the way between the two places of the first camera.
        assert!(eye.z > 8.99 && eye.z < 10.0 || eye.z < -19.9, "{eye:?}");
        assert!((fov - 40.0).abs() < 0.01 && eye.x == 0.0);
    }
    let over = at(2.02, 2.98);
    assert!(over.is_sorted_by(|a, b| a.1.x <= b.1.x), "steadily");
    assert!(over.iter().any(|(_, eye, _)| (5.0..15.0).contains(&eye.x)));
    for (_, eye, _) in at(3.05, 3.48) {
        near(*eye, Vec3::new(20.0, 2.0, 0.0), 1e-3);
    }
    assert_eq!(seen.last().unwrap().1, Vec3::new(0.0, 50.0, 0.0));
}

#[test]
fn it_covers_the_picture_and_says_lines() {
    let shows = r#""fade": [[0, 1, "linear"], [1, 0]], "fade_color": [1, 0, 0], "bars": 0.2,
        "lines": [{ "at": 1, "length": 0.5, "who": "Guard", "text": "Halt!" }]"#;
    let body = format!("{FLOOR}{}", scene(&[]));
    let (_folder, mut game) = game("cover", &[("scene", json(2.0, "back", shows))], &body);
    wait(&mut game, 2);
    let cover = |game: &Game| game.world().screen().cover().clone();
    assert_eq!(cover(&game), Default::default());
    let open = |game: &Game| {
        let ui = game.world().screen().ui();
        ["\u{1}scene", "\u{1}lines"].map(|name| ui.is_open(name))
    };
    assert_eq!(open(&game), [false, false]);
    tell(&mut game, "Scene", "play");
    wait(&mut game, 30);
    let now = cover(&game);
    assert_eq!((now.fade.0, now.bars), ([1.0, 0.0, 0.0], 0.2));
    assert!((now.fade.1 - 0.5).abs() < 0.02 && now.lines.is_empty());
    assert_eq!(open(&game), [true, false]);
    wait(&mut game, 45);
    let now = cover(&game);
    assert_eq!(now.fade.1, 0.0);
    let halt = (Some("Guard".to_owned()), "Halt!".to_owned());
    assert_eq!(now.lines, [halt]);
    assert_eq!(open(&game), [true, true]);
    wait(&mut game, 60);
    assert_eq!(cover(&game), Default::default());
    assert_eq!(open(&game), [false, false]);
}

const HAPPENS: &str = r#""roles": [{ "name": "Guard" }],
    "sounds": [{ "at": 0, "sound": "../sounds/boots.wav" },
               { "at": 0.5, "sound": "../sounds/boots.wav", "from": "Guard", "volume": 0.5, "length": 0.05, "fade": 0.02 }],
    "marks": [{ "at": 0, "name": "first" }, { "at": 1, "name": "look", "to": "Guard" },
              { "at": 1.8, "name": "gate", "always": true }, { "at": 2, "name": "last" }]"#;

fn starts(game: &mut Game) -> Vec<(bool, f32)> {
    let sounds = game.take_sounds().into_iter();
    let start = |command| match command {
        SoundCommand::Start(_, voice) => Some((voice.at.is_some(), voice.volume)),
        _ => None,
    };
    sounds.filter_map(start).collect()
}

fn guarded() -> String {
    format!(
        "{FLOOR}{}entity 2 \"Guard\"\n  position 5 0 0\n  script listens\n",
        scene(&[("Guard", 2)])
    )
}

#[test]
fn sounds_and_marks_come_in_time_and_once() {
    let (_folder, mut game) = game(
        "marks",
        &[("scene", json(2.0, "back", HAPPENS))],
        &guarded(),
    );
    wait(&mut game, 2);
    starts(&mut game);
    tell(&mut game, "Scene", "play");
    wait(&mut game, 10);
    assert_eq!(starts(&mut game), [(false, 1.0)]);
    wait(&mut game, 25);
    assert_eq!(starts(&mut game), [(true, 0.5)]);
    wait(&mut game, 100);
    assert!(starts(&mut game).is_empty());
    let lines = said(&mut game);
    let names: Vec<&str> = lines
        .iter()
        .map(|line| line.split(' ').next().unwrap())
        .collect();
    assert_eq!(
        names,
        ["first", "look", "I", "gate", "last", "end"],
        "{lines:?}"
    );
}

#[test]
fn sounds_pause_with_it_and_take_on_its_speed() {
    let sounds = r#""roles": [], "sounds": [{ "at": 0.2, "sound": "../sounds/boots.wav" }]"#;
    let (_folder, mut game) = game(
        "pause",
        &[("scene", json(4.0, "back", sounds))],
        &format!("{FLOOR}{}", scene(&[])),
    );
    wait(&mut game, 2);
    game.take_sounds();
    tell(&mut game, "Scene", "play");
    wait(&mut game, 30);
    let begun = game.take_sounds();
    let [SoundCommand::Start(first, voice)] = begun.as_slice() else {
        panic!("{begun:?}");
    };
    assert_eq!((voice.pitch, voice.start), (1.0, 0.0));
    let (first, seed) = (*first, voice.seed);

    tell(&mut game, "Scene", "slow");
    wait(&mut game, 3);
    assert_eq!(game.take_sounds(), [SoundCommand::Pitch(first, 0.5)]);

    tell(&mut game, "Scene", "pause");
    wait(&mut game, 60);
    let paused = game.take_sounds();
    let stops = matches!(paused.as_slice(), [SoundCommand::StopFade(ended, _)] if *ended == first);
    assert!(stops, "{paused:?}");
    let there = time(&game).unwrap();

    // It goes on where the cutscene is, with what chance had picked before.
    tell(&mut game, "Scene", "slow");
    wait(&mut game, 3);
    let again = game.take_sounds();
    let [SoundCommand::Start(second, voice)] = again.as_slice() else {
        panic!("{again:?}");
    };
    assert!(
        (voice.start - (there - 0.2)).abs() < 1e-3,
        "{voice:?} at {there}"
    );
    assert_eq!((voice.pitch, voice.seed), (0.5, seed));

    // Backwards nothing is heard.
    let second = *second;
    tell(&mut game, "Scene", "back");
    wait(&mut game, 3);
    let turned = game.take_sounds();
    let stops = matches!(turned.as_slice(), [SoundCommand::StopFade(ended, _)] if *ended == second);
    assert!(stops, "{turned:?}");
}

#[test]
fn a_skip_does_what_has_to_happen() {
    let (_folder, mut game) = game("skip", &[("scene", json(2.0, "stay", HAPPENS))], &guarded());
    wait(&mut game, 2);
    tell(&mut game, "Scene", "play");
    wait(&mut game, 10);
    said(&mut game);
    tell(&mut game, "Scene", "skip");
    wait(&mut game, 3);
    assert_eq!(said(&mut game), ["gate nil", "end scene true"]);
    tell(&mut game, "Scene", "play");
    wait(&mut game, 10);
    tell(&mut game, "Scene", "stop");
    wait(&mut game, 3);
    let lines = said(&mut game);
    assert_eq!(lines.last().unwrap(), "end scene false");
    assert!(!lines.iter().any(|line| line.starts_with("gate")));
}

#[test]
fn scripts_put_it_to_other_times_and_speeds() {
    let moves = r#""roles": [{ "name": "Lift", "position": [[[0, 0, "linear"], [2, 4]], 1, 0] }],
        "marks": [{ "at": 1, "name": "middle" }]"#;
    let body = format!("{FLOOR}{}entity 2 \"Lift\"\n", scene(&[("Lift", 2)]));
    let (_folder, mut game) = game("times", &[("scene", json(2.0, "back", moves))], &body);
    wait(&mut game, 2);
    let x = |game: &Game| position(game, "Lift").x;
    tell(&mut game, "Scene", "play");
    wait(&mut game, 12);
    tell(&mut game, "Scene", "seek");
    wait(&mut game, 1);
    assert!((x(&game) - 3.0).abs() < 0.1, "{}", x(&game));
    assert!(said(&mut game).is_empty(), "nothing in between happens");
    tell(&mut game, "Scene", "pause");
    wait(&mut game, 2);
    let there = x(&game);
    wait(&mut game, 60);
    assert_eq!(x(&game), there);
    tell(&mut game, "Scene", "on");
    wait(&mut game, 6);
    assert!((x(&game) - there - 0.2).abs() < 0.04);
    wait(&mut game, 60);
    assert_eq!(said(&mut game), ["end scene true"]);

    tell(&mut game, "Scene", "half");
    wait(&mut game, 60);
    assert!((x(&game) - 3.0).abs() < 0.05);
    tell(&mut game, "Scene", "back");
    wait(&mut game, 30);
    assert!((x(&game) - 3.0).abs() < 0.05);
    wait(&mut game, 100);
    assert_eq!(time(&game), None);
    let lines = said(&mut game);
    assert_eq!(lines.last().unwrap(), "end scene true", "{lines:?}");
    // The second time it began there. Backwards nothing is heard or told.
    assert_eq!(lines.iter().filter(|l| l.starts_with("middle")).count(), 1);

    tell(&mut game, "Scene", "wrong");
    wait(&mut game, 1);
    let lines = said(&mut game);
    assert!(
        lines[0].contains("the level has no sequence `none`"),
        "{lines:?}"
    );
    assert!(lines[1].contains("has no role `Nobody`, only `Lift`"));
    assert!(lines[2].contains("speeed"));
    assert_eq!(lines[3], "nil nil");
}

#[test]
fn it_brings_actors_of_its_own() {
    let brings = r#""roles": [{ "name": "Extra", "spawn": "extra",
        "position": [[[0, 1, "linear"], [2, 5]], 0, 0] }],
        "marks": [{ "at": 1, "name": "bow", "to": "Extra" }]"#;
    for ends in ["back", "stay"] {
        let body = format!(
            "prefab extra\n  node 1 \"Extra\"\n    model cube\n    script listens\n{FLOOR}{}",
            scene(&[])
        );
        let name = format!("extra-{ends}");
        let (_folder, mut game) = game(&name, &[("scene", json(2.0, ends, brings))], &body);
        wait(&mut game, 2);
        assert_eq!(game.world().find_by_name("Extra"), None);
        tell(&mut game, "Scene", "play");
        wait(&mut game, 62);
        near(position(&game, "Extra"), Vec3::new(3.07, 0.0, 0.0), 0.05);
        assert!(said(&mut game).contains(&"I hear bow".to_owned()));
        wait(&mut game, 70);
        match ends {
            "back" => assert_eq!(game.world().find_by_name("Extra"), None),
            _ => near(position(&game, "Extra"), Vec3::new(5.0, 0.0, 0.0), 1e-3),
        }
    }
}

#[test]
fn a_saved_game_goes_on_in_the_middle() {
    let moves = r#""roles": [
        { "name": "Ball", "position": [null, [[0, 3, "linear"], [4, 7]], null],
          "values": [{ "of": "property.heat", "parts": [[[0, 1], [4, 9]]] }] },
        { "name": "Extra", "spawn": "extra", "position": [0, 0, [[0, 0, "linear"], [4, 4]]] }],
        "marks": [{ "at": 0, "name": "first" }, { "at": 3, "name": "late" }]"#;
    for start_here in [true, false] {
        let folder = Folder::new(&format!("scenes-saved-{start_here}"));
        let scene = "entity 11 \"Scene\"\n  position 8 0 0\n  script director\n  sequence scene\n  role \"Ball\" 12\n";
        let scene = match start_here {
            true => scene.replace("sequence scene", "sequence scene start"),
            false => scene.to_owned(),
        };
        let body = plates(
            "parts 16 reach 48\n  remember",
            &format!(
                "{scene}entity 12 \"Ball\"\n  position 10 0.3 10\n  collider sphere 0.3 dynamic 2\n"
            ),
        );
        let body = format!("prefab extra\n  node 1 \"Extra\"\n    model cube\n{body}");
        let level = write(&folder, &[("scene", json(4.0, "back", moves))], &body);
        let data = folder.0.join("data");
        let play = || {
            let options = GameOptions {
                saves: Saves::open(&data, "one").unwrap(),
                ..GameOptions::default()
            };
            Game::new(Project::open(&level).unwrap(), options).unwrap()
        };
        let mut game = play();
        wait(&mut game, 1);
        if !start_here {
            tell(&mut game, "Scene", "play");
        }
        wait(&mut game, 60);
        let (at, then) = (position(&game, "Ball"), time(&game).unwrap());
        assert!((f64::from(at.y) - 3.0 - then).abs() < 1e-3, "{at:?} {then}");
        assert_eq!(said(&mut game).len(), 1);
        game.save().unwrap();
        drop(game);

        let mut game = play();
        wait(&mut game, 1);
        assert!((time(&game).unwrap() - then - STEP).abs() < 1e-6);
        let ball = position(&game, "Ball");
        assert!((f64::from(ball.y) - 3.0 - then - STEP).abs() < 1e-3);
        let extra = position(&game, "Extra");
        assert!((f64::from(extra.z) - then - STEP).abs() < 1e-3, "{extra:?}");
        let extras = game.world().entities().iter();
        assert_eq!(extras.filter(|(_, e)| e.name == "Extra").count(), 1);
        assert!(said(&mut game).is_empty(), "the beginning is not again");
        // Far away it waits, and goes on for who comes back.
        walk(&mut game, 400.0);
        assert_eq!(game.world().find_by_name("Scene"), None);
        walk(&mut game, -400.0);
        wait(&mut game, 240);
        let lines = said(&mut game);
        assert!(lines[0].starts_with("late"), "{lines:?}");
        assert_eq!(lines[1..], ["end scene true"]);
        let ball = position(&game, "Ball");
        assert!(
            (ball.y - 0.3).abs() < 0.02 && (ball.x - 10.0).abs() < 0.02,
            "{ball:?}"
        );
        assert_eq!(game.world().find_by_name("Extra"), None);
        assert_eq!(game.world().property(12, "heat"), None);
        game.save().unwrap();
        drop(game);

        // It is over, so the level does not begin it again.
        let mut game = play();
        wait(&mut game, 5);
        assert_eq!(time(&game), None);
        assert!(said(&mut game).is_empty());
    }
}

#[test]
fn what_is_missing_is_said_once_and_the_game_goes_on() {
    let odd = r#""roles": [{ "name": "Guard", "clips": [{ "at": 0, "length": 2, "clip": "swim" }],
        "values": [{ "of": "light.intensity", "parts": [1] }, { "of": "taste", "parts": [1] }] }]"#;
    let body = format!(
        "{FLOOR}{}entity 2 \"Guard\"\n  position 0 0.9 0\n{GUY}",
        scene(&[("Guard", 2)])
    );
    let (_folder, mut game) = game("missing", &[("scene", json(2.0, "back", odd))], &body);
    wait(&mut game, 2);
    tell(&mut game, "Scene", "play");
    wait(&mut game, 30);
    let log = game.world_mut().take_log();
    let has = |text: &str| log.iter().filter(|(_, line)| line.contains(text)).count();
    assert_eq!(has("swim"), 1, "{log:?}");
    assert_eq!(has("`Guard` has no light"), 1, "{log:?}");
    assert_eq!(has("there is no value `taste`"), 1, "{log:?}");
}

/// Draws an opening of the example on the GPU. `FORGE_WORLD_PICTURE` names a folder to keep the
/// images in.
#[test]
fn the_gpu_draws_a_cutscene() {
    let folder = Folder::new("scenes-drawn");
    copy_folder(&key_and_door(), &folder.0);
    let opening = r#""roles": [
        { "name": "Hero", "position": [[[0, -4, "linear"], [3, 0]], 0.91, 5], "turn": [0, -90, 0],
          "clips": [{ "at": 0, "length": 3, "clip": "walk", "looping": true, "blend_out": 0.3 }] },
        { "name": "Camera", "spawn": "lens", "position": [[[0, -2], [3, 1.5]], 1.4, [[0, 9], [3, 8]]],
          "turn": [-4, [[0, 12], [3, 14]], 0] }],
        "cuts": [{ "at": 0, "camera": "Camera" }], "bars": 0.24, "fade": [[0, 1], [0.6, 0]],
        "lines": [{ "at": 1, "length": 2, "who": "Hero", "text": "There has to be a key somewhere." }]"#;
    folder.write(
        "scenes/opening.bsseq",
        json(3.0, "back", opening).as_bytes(),
    );
    let asset = Asset::from_file(&folder.0, AssetKind::Sequence, "scenes/opening.bsseq").unwrap();
    let path = folder.0.join("levels/gate.bslevel");
    let level = std::fs::read_to_string(&path).unwrap();
    let new = format!(
        "asset opening sequence \"scenes/opening.bsseq\"\n  sha256 {}\n  bytes {}\n\n\
         prefab lens\n  node 1 \"Lens\"\n    camera fov 45 near 0.1 far 200\n\nprefab guard\n",
        asset.sha256, asset.bytes
    );
    let level = level.replacen("prefab guard\n", &new, 1);
    let scene = "\nentity 900 \"Opening\"\n  sequence opening start\n  role \"Hero\" 3\n";
    std::fs::write(&path, level + scene).unwrap();

    let mut game = start(&path);
    let (width, height) = (960, 540);
    game.set_window(width as usize, height as usize);
    let mut capture = SceneCapture::new().unwrap();
    let (mut show, mut overlay) = (Show::default(), Overlay::default());
    show.sync(&game, capture.renderer_mut()).unwrap();
    let mut draw = |game: &Game, name: &str| {
        let ctx = capture.renderer().context().clone();
        let format = capture.format();
        let image = show
            .frame(&game.picture(), 0.0, |frame| {
                capture.capture_with(frame, width, height, |image, size| {
                    overlay.draw(game, &ctx, format, image, size)
                })
            })
            .unwrap();
        assert_eq!(overlay.take_notes(), [""; 0]);
        if let Some(folder) = std::env::var_os("FORGE_WORLD_PICTURE") {
            let mut data = format!("P6 {width} {height} 255\n").into_bytes();
            data.extend(image.rgba.chunks(4).flat_map(|pixel| &pixel[..3]));
            std::fs::write(std::path::Path::new(&folder).join(name), data).unwrap();
        }
        image
    };
    wait(&mut game, 20);
    let early = draw(&game, "cutscene-1.ppm");
    wait(&mut game, 80);
    let later = draw(&game, "cutscene-2.ppm");
    // Bars of 12 % of the height each, and the picture between them.
    // The game shows its clock in the middle of the upper one.
    for x in (0..400).step_by(16) {
        assert_eq!(later.pixel(x, 20), [0; 3]);
        assert_eq!(later.pixel(x, 480), [0; 3]);
    }
    let light = |image: &gpu::scene::CapturedImage| -> u64 {
        let middle = (0..width).flat_map(|x| (80..380).map(move |y| (x, y)));
        middle
            .map(|(x, y)| image.pixel(x, y).iter().map(|c| u64::from(*c)).sum::<u64>())
            .sum()
    };
    assert!(
        light(&later) > light(&early) + light(&early) / 10,
        "it fades in"
    );
    let words = (200..760).flat_map(|x| (440..539).map(move |y| (x, y)));
    let white = words.filter(|(x, y)| later.pixel(*x, *y).iter().all(|c| *c > 230));
    assert!(white.count() > 100, "somebody says something");
    wait(&mut game, 100);
    let over = draw(&game, "cutscene-3.ppm");
    assert_ne!(over.pixel(100, 20), [0; 3]);
}
