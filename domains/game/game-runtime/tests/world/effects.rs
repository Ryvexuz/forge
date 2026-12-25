//! Particle effects that belong to a level.

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, NetSettings, Project, Show, ShownLight};
use game_script::{Event, GameHost as _};
use gpu::scene::SceneCapture;

use crate::net::{HERO, RULES, Table, arena, bad_line, no_line, pairs, write_scripts};
use crate::support::{Folder, start, wait};

/// Sparks that fall and light their surroundings.
const FIRE: &str = r#"{
  "format": "particle-effect", "version": 1,
  "emitters": [{
    "name": "sparks", "rate": 60, "life": 1, "speed": 0, "gravity": 1,
    "hits": { "bounce": 0 }, "size": 0.1,
    "look": { "picture": "../textures/spark.png" },
    "lamp": { "intensity": 5, "range": 4, "most": 2 }
  }]
}"#;
/// Ten at once and nothing after them.
const PUFF: &str = r#"{
  "format": "particle-effect", "version": 1,
  "emitters": [{
    "name": "dust", "rate": 0, "looping": false, "life": 0.5,
    "bursts": [{ "count": 10 }], "speed": 2, "shape": { "kind": "cone", "angle": 0 }
  }]
}"#;
pub const FILES: [(&str, &str); 3] = [
    ("fire", "effects/fire.bsfx"),
    ("puff", "effects/puff.bsfx"),
    ("spark", "textures/spark.png"),
];

pub fn files(folder: &Folder) {
    folder.write(FILES[0].1, FIRE.as_bytes());
    folder.write(FILES[1].1, PUFF.as_bytes());
    folder.write(FILES[2].1, b"a picture");
}

/// Emitter names and numbers of particles.
fn shown(game: &Game) -> Vec<(String, usize)> {
    let picture = game.picture();
    let batches = picture
        .effects
        .iter()
        .flat_map(|shown| shown.running.batches());
    batches
        .map(|b| (b.emitter().name.clone(), b.len()))
        .collect()
}

pub fn count(game: &Game, emitter: &str) -> usize {
    let all = shown(game).into_iter().filter(|(name, _)| name == emitter);
    all.map(|(_, count)| count).sum()
}

pub fn places(game: &Game) -> Vec<Vec3> {
    let mut all = Vec::new();
    for shown in &game.picture().effects {
        for batch in shown.running.batches() {
            batch.draw(shown.part, &mut all, |p| p.position);
        }
    }
    all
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

#[test]
fn an_effect_burns_from_the_start_and_lands_on_the_ground() {
    let folder = Folder::new("effect-part");
    files(&folder);
    let body = "world\n  wind 1 0 0\nentity 1 \"Torch\"\n  position 0 3 0\n  effect fire amount 0.5\n\
        entity 2 \"Floor\"\n  position 0 0 0\n  collider box 20 1 20 static\n\
        entity 3 \"Lamp\"\n  position 0 5 0\n  light point 4 color 1 1 1 intensity 1\n";
    let level = folder.level("fire", &FILES, body);
    let mut game = start(&level);
    wait(&mut game, 120);
    let burning = count(&game, "sparks");
    assert!((28..=31).contains(&burning), "{burning}");
    // The floor's top is at 0.5, and a spark is 0.05 above it when it lies there.
    let places = places(&game);
    assert!(places.iter().all(|p| p.y > 0.54), "{places:?}");
    let lying = places.iter().filter(|p| p.y < 0.56).count();
    assert!(lying >= 5, "{places:?}");
    let picture = game.picture();
    assert_eq!(
        picture.effects[0].effect.pictures["../textures/spark.png"],
        "spark"
    );
    let lamps: Vec<&ShownLight> = picture
        .lights
        .iter()
        .filter(|l| l.entity.is_none())
        .collect();
    assert_eq!((lamps.len(), picture.lights.len()), (2, 3));
    // Particles decide nothing.
    let quiet = folder.level(
        "quiet",
        &FILES,
        &body.replace("  effect fire amount 0.5\n", ""),
    );
    let mut other = start(&quiet);
    wait(&mut other, 120);
    assert_eq!(other.checksum(), game.checksum());
}

const DUST: &str = r#"
function on_event(name)
    if name == "burn" then fire = effects.play("fire", { on = entity, at = vector.create(0, 1, 0) }) end
    if name == "out" then effects.stop(fire) end
    if name == "puff" then
        effects.play("puff", { at = vector.create(5, 0, 0), direction = vector.create(0, 0, -1), size = 2 })
    end
    if name == "gone" then entity:destroy() end
end
"#;

#[test]
fn a_script_starts_and_stops_effects() {
    let folder = Folder::new("effect-script");
    files(&folder);
    let mut assets = write_scripts(&folder, &[("dust", DUST)]);
    assets.extend(FILES.map(|(a, b)| (a.to_owned(), b.to_owned())));
    let body = "entity 1 \"Barrel\"\n  position 0 9 0\n  script dust\n";
    let mut game = start(&folder.level("dust", &pairs(&assets), body));
    wait(&mut game, 5);
    assert_eq!(shown(&game), []);

    say(&mut game, "puff");
    wait(&mut game, 16);
    assert_eq!(shown(&game), [("dust".to_owned(), 10)]);
    // A quarter of a second along -z at 2 metres per second.
    for place in places(&game) {
        assert!(
            (place - Vec3::new(5.0, 0.0, -0.5)).length() < 0.05,
            "{place:?}"
        );
    }
    wait(&mut game, 30);
    assert!(game.picture().effects.is_empty(), "it is over");

    say(&mut game, "burn");
    wait(&mut game, 30);
    assert!((27..=30).contains(&count(&game, "sparks")));
    // It goes where its entity goes, but the sparks that are out there stay behind.
    let mut at = game.world().transform(1).unwrap();
    at.translation.x = 7.0;
    game.world_mut().set_transform(1, at).unwrap();
    wait(&mut game, 30);
    let all = places(&game);
    let (near, far) = (
        all.iter().filter(|p| p.x == 0.0).count(),
        all.iter().filter(|p| p.x == 7.0).count(),
    );
    assert!(
        near > 20 && far > 20 && near + far == all.len(),
        "{near} {far} {}",
        all.len()
    );

    say(&mut game, "out");
    wait(&mut game, 30);
    assert!((25..=35).contains(&count(&game, "sparks")), "they live on");
    wait(&mut game, 40);
    assert!(game.picture().effects.is_empty());

    say(&mut game, "burn");
    wait(&mut game, 20);
    say(&mut game, "gone");
    wait(&mut game, 30);
    assert!(count(&game, "sparks") > 10);
    wait(&mut game, 60);
    assert!(
        game.picture().effects.is_empty(),
        "nothing burns without its entity"
    );
}

#[test]
fn what_is_wrong_with_an_effect_is_said_before_the_level_starts() {
    let folder = Folder::new("effect-wrong");
    files(&folder);
    folder.write("effects/bad.bsfx", FIRE.replace("rate", "rat").as_bytes());
    let body = "entity 1 \"Torch\"\n  effect fire\n";
    let assets = [FILES[0], ("bad", "effects/bad.bsfx")];
    let level = folder.level("wrong", &assets, body);
    let error = Game::new(Project::open(&level).unwrap(), GameOptions::default()).unwrap_err();
    for words in [
        "asset `fire` (effects/fire.bsfx): it needs `textures/spark.png`, which is no asset",
        "asset `bad` (effects/bad.bsfx)",
        "there is no field called `rat`",
    ] {
        assert!(error.contains(words), "{error}");
    }
}

#[test]
fn everybody_sees_effects_and_those_who_come_later_see_what_still_burns() {
    let mut table = Table::build(
        "effects",
        bad_line(),
        NetSettings::default(),
        None,
        |folder| {
            files(folder);
            let mut assets =
                write_scripts(folder, &[("rules", RULES), ("hero", HERO), ("dust", DUST)]);
            assets.extend(FILES.map(|(a, b)| (a.to_owned(), b.to_owned())));
            let body = arena("entity 1 \"Barrel\"\n  position 0 9 0\n  script dust\n");
            folder.level("arena", &pairs(&assets), &body)
        },
    );
    table.join(1);
    table.all_playing();
    say(&mut table.server, "burn");
    table.wait(90);
    assert!(count(&table.guests[0], "sparks") > 40);
    table.join(2);
    table.all_playing();
    table.wait(90);
    assert!(count(&table.guests[1], "sparks") > 40);
    say(&mut table.server, "out");
    table.wait(150);
    for guest in &table.guests {
        assert_eq!(shown(guest), []);
    }
    table.net.set(no_line());
    table.wait(60);
    say(&mut table.server, "puff");
    table.wait(20);
    for guest in &table.guests {
        assert_eq!(count(guest, "dust"), 10);
    }
    // A dedicated server has no eyes.
    assert!(table.server.picture().effects.is_empty());
    say(&mut table.server, "burn");
    table.wait(60);
    say(&mut table.server, "gone");
    table.wait(200);
    table.join(3);
    table.all_playing();
    table.wait(60);
    for guest in &table.guests {
        assert_eq!(shown(guest), []);
    }
}

#[test]
fn the_gpu_draws_particles_with_their_pictures_and_trails() {
    let folder = Folder::new("effect-drawn");
    // One that stands still at the left, and one that leaves a trail on its way up at the right.
    let effect = |picture: &str| {
        format!(
            r#"{{
  "format": "particle-effect", "version": 1,
  "emitters": [{{
    "name": "sign", "rate": 0, "looping": false, "bursts": [{{ "count": 1 }}], "life": 100,
    "shape": {{ "kind": "sphere", "radius": 0 }}, "speed": 0, "size": 2,
    "velocity": [[0, 0], [0, 0], [0, 0]],
    "color_over": [[0, 1, 1, 1, 1]], "look": {{ "picture": "{picture}" }}
  }}, {{
    "name": "rocket", "rate": 0, "looping": false, "bursts": [{{ "count": 1 }}], "life": 100,
    "shape": {{ "kind": "cone", "angle": 0 }}, "speed": 2, "size": 0.4,
    "color": [0, 0, 4, 1], "color_over": [[0, 1, 1, 1, 1]],
    "trail": {{ "seconds": 1, "points": 10, "alone": true }}
  }}]
}}"#
        )
    };
    let halves: Vec<u8> = (0..64 * 64)
        .flat_map(|i| match i % 64 < 32 {
            true => [255, 0, 0, 255],
            false => [0, 255, 0, 255],
        })
        .collect();
    let halves = mediaio::png::export_rgba_png_bytes(64, 64, &halves).unwrap();
    folder.write("halves.png", &halves);
    folder.write("broken.png", b"a picture");
    let mut capture = SceneCapture::new().unwrap();
    let mut show = Show::default();
    let mut look = |picture: &str| {
        folder.write("sign.bsfx", effect(picture).as_bytes());
        let level = folder.level(
            "sign",
            &[("sign", "sign.bsfx"), ("picture", picture)],
            "world\n  sky-top 0 0 0\n  sky-horizon 0 0 0\n  sky-ambient 0\n\
             entity 1 \"Camera\"\n  position 0 0 4\n  camera fov 60 near 0.1 far 100\n\
             entity 2 \"Sign\"\n  effect sign\n",
        );
        let mut game = start(&level);
        wait(&mut game, 60);
        show.sync(&game, capture.renderer_mut()).unwrap();
        let image = show.frame(&game.picture(), 0.0, |frame| capture.capture(frame, 96, 96));
        let image = image.unwrap();
        if let Some(folder) = std::env::var_os("FORGE_WORLD_PICTURE") {
            let png = mediaio::png::export_rgba_png_bytes(96, 96, &image.rgba).unwrap();
            std::fs::write(std::path::Path::new(&folder).join(picture), png).unwrap();
        }
        (image, show.take_notes())
    };
    let strong = |pixel: [u8; 3], channel: usize| {
        let other = (0..3).filter(|c| *c != channel).map(|c| pixel[c]).max();
        pixel[channel] > 100 && i32::from(pixel[channel]) > 2 * i32::from(other.unwrap())
    };
    let (image, notes) = look("halves.png");
    assert_eq!(notes, [""; 0]);
    // The sign reaches a metre to each side of the middle, which is about 20 pixels.
    assert!(strong(image.pixel(34, 60), 0), "{:?}", image.pixel(34, 60));
    assert!(strong(image.pixel(62, 60), 1), "{:?}", image.pixel(62, 60));
    // Above the sign only the trail of what flew up.
    assert!(strong(image.pixel(48, 20), 2), "{:?}", image.pixel(48, 20));
    assert!(!strong(image.pixel(34, 20), 2));
    // A picture that cannot be read leaves soft dots, and somebody hears of it.
    let (image, notes) = look("broken.png");
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("texture `picture`"), "{notes:?}");
    let [r, g, b] = image.pixel(40, 55);
    assert!(
        r > 60 && r.abs_diff(g) < 12 && r.abs_diff(b) < 12,
        "{r} {g} {b}"
    );
}
