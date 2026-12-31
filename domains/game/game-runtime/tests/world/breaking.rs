//! Walls, crates and panes that come apart, under real physics.

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, STEP, Saves, Show, SoundCommand};
use game_script::{GameHost as _, NavHost as _, Ray, ScriptValue};
use gpu::scene::SceneCapture;

use crate::parts::{WALKER, plates, walk};
use crate::support::{Folder, cube, position, start, step, wait};

const FLOOR: &str = "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 60 1 60 static\n";
/// Four metres wide, three high, standing on the floor.
const WALL: &str = "entity 1 \"Wall\"\n  position 0 1.5 0\n  scale 4 3 0.3\n  model cube\n  \
                    collider box 1 1 1 static\n  script tells\n  \
                    breakable chunks 60 again 3 held bottom";

/// Keeps what it hears about.
const TELLS: &str = "
    function on_break(event)
        entity:set('times', (entity:get('times') or 0) + 1)
        entity:set('cause', event.cause)
        entity:set('share', event.share)
        entity:set('area', (entity:get('area') or 0) + event.area)
        assert(event.share <= entity.broken + 1e-3)
    end";

fn game(name: &str, scripts: &[(&str, &str)], body: &str) -> (Folder, Game) {
    let folder = Folder::new(name);
    folder.write("cube.glb", &cube(6));
    folder.write("crack.wav", &wav());
    folder.write("tells.luau", TELLS.as_bytes());
    let mut assets = vec![
        ("cube".to_owned(), "cube.glb".to_owned()),
        ("crack".to_owned(), "crack.wav".to_owned()),
        ("tells".to_owned(), "tells.luau".to_owned()),
    ];
    for (name, text) in scripts {
        folder.write(&format!("{name}.luau"), text.as_bytes());
        assets.push(((*name).to_owned(), format!("{name}.luau")));
    }
    let assets: Vec<(&str, &str)> = assets
        .iter()
        .map(|(n, p)| (n.as_str(), p.as_str()))
        .collect();
    let level = folder.level(name, &assets, &format!("{FLOOR}{body}"));
    let game = start(&level);
    (folder, game)
}

/// A tenth of a second of silence.
pub fn wav() -> Vec<u8> {
    let samples = 800_u32;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + samples * 2).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(8_000_u32.to_le_bytes());
    out.extend(16_000_u32.to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend((samples * 2).to_le_bytes());
    out.resize(out.len() + samples as usize * 2, 0);
    out
}

fn number(game: &Game, name: &str, key: &str) -> f64 {
    let id = game.world().find_by_name(name).unwrap();
    match game.world().property(id, key) {
        Some(ScriptValue::Number(n)) => n,
        None => 0.0,
        other => panic!("{key} is {other:?}"),
    }
}

/// Where the joints of the pieces of an entity are, if it is drawn in pieces.
pub fn pieces(game: &Game, name: &str) -> Option<Vec<Vec3>> {
    let id = game.world().find_by_name(name).unwrap();
    let picture = game.picture();
    let shown = picture.models.iter().find(|m| m.entity == id)?;
    let joints = &shown.pose.as_ref()?.joints;
    Some(
        joints
            .iter()
            .map(|m| Vec3::new(m[0][3], m[1][3], m[2][3]))
            .collect(),
    )
}

pub fn hits(game: &Game, from: Vec3, to: Vec3) -> Option<String> {
    let world = game.world();
    let hit = world.raycast(Ray {
        origin: from,
        direction: (to - from).normalize(),
        max_distance: (to - from).length(),
        ignore: None,
    })?;
    world.name(hit.entity)
}

#[test]
fn a_ball_makes_a_hole_in_a_wall_that_stays_up() {
    let ball =
        "entity 2 \"Ball\"\n  position 0 2 6\n  collider sphere 0.3 dynamic 30\n  script throw";
    let throw = "function start() entity.velocity = vector.create(0, 1, -18) end";
    let body = format!("{WALL} sound crack\n{ball}\n");
    let (_folder, mut game) = game("hole", &[("throw", throw)], &body);
    wait(&mut game, 5);
    assert_eq!(
        pieces(&game, "Wall"),
        None,
        "whole things are drawn as they are"
    );
    let heard = |game: &mut Game| {
        let commands = game.take_sounds().into_iter();
        commands
            .filter(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "crack"))
            .count()
    };
    assert_eq!(heard(&mut game), 0);
    wait(&mut game, 60);
    assert!(number(&game, "Wall", "times") >= 1.0);
    assert!(heard(&mut game) >= 1);
    let share = number(&game, "Wall", "share");
    assert!((0.01..0.9).contains(&share), "{share}");
    let places = pieces(&game, "Wall").unwrap();
    assert!(places.len() >= 150, "{}", places.len());
    let home = Vec3::new(0.0, 1.5, 0.0);
    let still = places
        .iter()
        .filter(|at| (**at - home).length() < 1e-4)
        .count();
    assert!(
        still * 3 > places.len() && still < places.len(),
        "{still} of {}",
        places.len()
    );
    // The wall has not moved, and what still stands is the wall for rays.
    assert_eq!(position(&game, "Wall"), home);
    let seen = |x: f32| hits(&game, Vec3::new(x, 0.1, 3.0), Vec3::new(x, 0.1, -3.0));
    assert_eq!(seen(-1.9).as_deref(), Some("Wall"));
}

#[test]
fn a_crate_breaks_from_high_up_but_not_from_low_down() {
    let thing = |id: u32, name: &str, x: f32, y: f32| {
        format!(
            "entity {id} \"{name}\"\n  position {x} {y} 0\n  model cube\n  script tells\n  \
             collider box 1 1 1 dynamic 40\n  breakable chunks 20 strength 1500\n"
        )
    };
    let body = thing(1, "High", -5.0, 8.0) + &thing(2, "Low", 5.0, 0.55);
    let (_folder, mut game) = game("crates", &[], &body);
    wait(&mut game, 120);
    assert_eq!(number(&game, "Low", "times"), 0.0);
    // It may have cracks, but every piece is still in its place.
    let low = position(&game, "Low");
    for at in pieces(&game, "Low").unwrap_or_default() {
        assert!((at - low).length() < 1e-3, "{at:?} {low:?}");
    }
    assert!((position(&game, "Low").y - 0.5).abs() < 0.02);
    let share = number(&game, "High", "share");
    assert!(share > 0.2, "{share}");
    let places = pieces(&game, "High").unwrap();
    assert!(places.len() >= 18);
    // The entity goes where its largest part goes, which is not far from the ground.
    let largest = position(&game, "High");
    assert!(
        places.iter().any(|at| (*at - largest).length() < 1e-3),
        "{largest:?}"
    );
    assert!(largest.y < 1.5, "{largest:?}");
}

#[test]
fn a_pane_breaks_in_the_middle_and_keeps_its_rim() {
    let pane = "entity 1 \"Pane\"\n  position 0 2 0\n  scale 2 2 0.02\n  model cube\n  \
                collider box 1 1 1 static\n  breakable shards 80 strength 200 density 2500 held edges\n\
                entity 2 \"Hand\"\n  position 5 1 0\n  script hand\n";
    let hand = "
        function start()
            local pane = world.find('Pane')
            assert(pane.broken == 0 and entity.broken == nil)
            pane:strike(8, pane.position, 0.6)
            local fine, why = pcall(entity.strike, entity, 8)
            assert(not fine and string.find(tostring(why), 'is not breakable'), tostring(why))
        end";
    let (_folder, mut game) = game("pane", &[("hand", hand)], pane);
    wait(&mut game, 90);
    let through = |x: f32, y: f32| hits(&game, Vec3::new(x, y, 1.0), Vec3::new(x, y, -1.0));
    assert_eq!(through(0.0, 2.0), None, "a hole");
    for (x, y) in [(0.98, 2.9), (-0.98, 1.1), (-0.98, 2.9), (0.98, 1.1)] {
        assert_eq!(
            through(x, y).as_deref(),
            Some("Pane"),
            "the frame at {x} {y}"
        );
    }
}

#[test]
fn an_explosion_breaks_and_throws_what_is_near() {
    let bomb = "
        function start()
            task.delay(0.1, function()
                world.blast(entity.position, 5, 3000, 8)
                entity:destroy()
            end)
        end";
    let body = format!(
        "{WALL}\n\
         entity 2 \"Bomb\"\n  position 0 1 1.5\n  script bomb\n\
         entity 3 \"Near\"\n  position 2 0.25 2\n  collider box 0.5 0.5 0.5 dynamic 5\n\
         entity 4 \"Far\"\n  position 9 0.25 9\n  collider box 0.5 0.5 0.5 dynamic 5\n\
         entity 5 \"Other wall\"\n  position 0 1.5 -9\n  scale 4 3 0.3\n  model cube\n  \
         collider box 1 1 1 static\n  breakable chunks 30 held bottom\n"
    );
    let (_folder, mut game) = game("blast", &[("bomb", bomb)], &body);
    wait(&mut game, 60);
    let world = game.world();
    let cause = world.property(world.find_by_name("Wall").unwrap(), "cause");
    assert_eq!(cause, Some(ScriptValue::Text("blast".into())));
    assert!((position(&game, "Near") - Vec3::new(2.0, 0.25, 2.0)).length() > 0.5);
    assert!((position(&game, "Far") - Vec3::new(9.0, 0.25, 9.0)).length() < 0.05);
    assert_eq!(pieces(&game, "Other wall"), None);
    // Debris flew away from the bomb, which stood before the wall.
    let places = pieces(&game, "Wall").unwrap();
    assert!(places.iter().any(|at| at.z < -1.0));
}

#[test]
fn destroying_takes_every_piece_away() {
    let hand = "
        function start()
            world.find('Wall'):shatter()
            task.delay(0.5, function() world.find('Wall'):destroy() end)
        end";
    let body = format!("{WALL}\nentity 2 \"Hand\"\n  script hand\n");
    let (_folder, mut game) = game("gone", &[("hand", hand)], &body);
    wait(&mut game, 20);
    assert!((number(&game, "Wall", "share") - 1.0).abs() < 1e-6);
    let count = |game: &Game| game.picture().models.len();
    assert_eq!(count(&game), 1);
    wait(&mut game, 20);
    assert_eq!(count(&game), 0);
    for x in [-3.0, -1.0, 0.0, 1.0, 3.0] {
        let from = Vec3::new(x, 4.0, 0.0);
        let below = hits(&game, from, Vec3::new(x, -0.2, 0.0));
        assert_eq!(below.as_deref(), Some("Floor"));
    }
}

#[test]
fn something_shattered_comes_apart_by_itself() {
    let hand = "function start() world.find('Wall'):shatter() end";
    let wall = "entity 1 \"Wall\"\n  position 0 1.5 0\n  scale 4 3 0.3\n  model cube\n  \
        collider box 1 1 1 dynamic 900\n  breakable chunks 40\n  script tells\n";
    let body = format!("{wall}\nentity 2 \"Hand\"\n  script hand\n");
    let play = |name: &str| {
        let (_folder, mut game) = game(name, &[("hand", hand)], &body);
        wait(&mut game, 60);
        pieces(&game, "Wall").unwrap()
    };
    let places = play("shatter-1");
    // It has bulged to the front and lies there.
    let front = places.iter().filter(|at| at.z > 0.3).count();
    assert!(front * 2 > places.len(), "{places:?}");
    let highest = places.iter().map(|at| at.y).fold(0.0, f32::max);
    assert!(highest < 2.6, "{highest}");
    assert_eq!(play("shatter-2"), places);
}

#[test]
fn the_same_game_breaks_the_same_way() {
    let play = |name: &str| {
        let ball = "entity 2 \"Ball\"\n  position 0.4 2 6\n  collider sphere 0.3 dynamic 30\n  script throw";
        let throw = "function start() entity.velocity = vector.create(0, 1, -18) end";
        let (_folder, mut game) = game(name, &[("throw", throw)], &format!("{WALL}\n{ball}\n"));
        wait(&mut game, 90);
        (pieces(&game, "Wall").unwrap(), game.checksum())
    };
    assert_eq!(play("same-1"), play("same-2"));
}

#[test]
fn walkers_go_through_a_hole_and_around_what_lies_there() {
    // The blast moves by a little more than a centimetre from one to the next.
    let ways: Vec<_> = (0..12).map(way_through_a_hole).collect();
    let open = ways.iter().filter(|&&open| open).count();
    // The engine before this one opened 11 of these 12, and this one opens all of them.
    assert!(open >= 11, "{open} of 12 are open: {ways:?}");
}

/// Whether the way through a wall is open after one blast. If it is, it has to go around what lies there.
fn way_through_a_hole(start_of: u8) -> bool {
    let aside = f32::from(start_of) * 0.013;
    let bomb = format!(
        "
        function on_event()
            world.blast(vector.create({aside}, 0.8, 0.5), 2, 900, 9)
            world.find('Block'):shatter()
        end"
    );
    // A strip of floor that the wall closes from edge to edge.
    let body = "world\n  size 60 20 60\n  navigation radius 0.3 height 1.8 climb 0.35 slope 50\n\
        entity 1 \"Wall\"\n  position 0 1.5 0\n  scale 5 3 0.06\n  model cube\n  \
        collider box 1 1 1 static\n  breakable shards 60 strength 200 held top\n\
        entity 2 \"Strip\"\n  position 0 0.01 0\n  collider box 5 0.02 30 static\n\
        entity 3 \"Bomb\"\n  script bomb\n\
        entity 4 \"Block\"\n  position 0 0.52 5\n  scale 1.4 1 1\n  model cube\n  \
        collider box 1 1 1 dynamic 500\n  breakable chunks 2\n";
    let folder = Folder::new(&format!("ways-{start_of}"));
    folder.write("cube.glb", &cube(6));
    folder.write("bomb.luau", bomb.as_bytes());
    let level = folder.level("ways", &[("cube", "cube.glb"), ("bomb", "bomb.luau")], body);
    let mut game = start(&level);
    wait(&mut game, 30);
    let (from, to) = (Vec3::new(0.0, 0.0, 9.0), Vec3::new(0.0, 0.0, -9.0));
    let way = |game: &Game| game.world().path(from, to, None).unwrap();
    assert!(!way(&game).complete);
    game.send_event(
        Some(3),
        game_script::Event {
            name: "now".to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        },
    );
    wait(&mut game, 400);
    let through = way(&game);
    if !through.complete {
        return false;
    }
    // The way leads through the hole and around the halves of the block.
    assert!(through.points.len() > 3, "{through:?}");
    for pair in through.points.windows(2) {
        let up = Vec3::new(0.0, 0.45, 0.0);
        let hit = hits(&game, pair[0] + up, pair[1] + up);
        assert_eq!(hit, None, "start {start_of}, {pair:?}");
    }
    true
}

#[test]
fn walkers_know_of_a_new_hole_in_what_was_broken_before() {
    let hand = "
        function on_event(name)
            if name == 'chip' then
                world.find('Wall'):strike(4000, vector.create(-2, 2.2, 0), 1)
            else
                world.find('Wall'):strike(4000, vector.create(0, 1, 0), 1.3)
            end
        end";
    let body = "world\n  size 60 20 60\n  navigation radius 0.3 height 1.8 climb 0.35 slope 50\n\
        entity 1 \"Wall\"\n  position 0 1.5 0\n  scale 5 3 0.06\n  model cube\n  \
        collider box 1 1 1 static\n  breakable shards 60 strength 200 held top\n\
        entity 2 \"Strip\"\n  position 0 0.01 0\n  collider box 5 0.02 30 static\n\
        entity 3 \"Hand\"\n  script hand\n";
    let folder = Folder::new("again");
    folder.write("cube.glb", &cube(6));
    folder.write("hand.luau", hand.as_bytes());
    let level = folder.level(
        "again",
        &[("cube", "cube.glb"), ("hand", "hand.luau")],
        body,
    );
    let mut game = start(&level);
    wait(&mut game, 30);
    let (from, to) = (Vec3::new(0.0, 0.0, 9.0), Vec3::new(0.0, 0.0, -9.0));
    let way = |game: &Game| game.world().path(from, to, None).unwrap();
    let tell = |game: &mut Game, name: &str| {
        let event = game_script::Event {
            name: name.to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        };
        game.send_event(Some(3), event);
    };
    // A corner comes off and lies still. What stands is one thing, before and after.
    tell(&mut game, "chip");
    wait(&mut game, 240);
    assert!(pieces(&game, "Wall").is_some());
    assert!(!way(&game).complete);
    // Before anything else has come to rest there is a way.
    tell(&mut game, "now");
    wait(&mut game, 25);
    let through = way(&game);
    assert!(through.complete, "{through:?}");
}

/// Loads a level with its saved game.
fn play(level: &std::path::Path, data: &std::path::Path) -> Game {
    let options = GameOptions {
        saves: Saves::open(data, "one").unwrap(),
        ..GameOptions::default()
    };
    let mut game = Game::new(Project::open(level).unwrap(), options).unwrap();
    step(&mut game);
    game
}

#[test]
fn what_is_broken_stays_broken_when_it_sleeps_and_in_the_saved_game() {
    let breaks = "
        function start()
            entity:strike(1500, entity.position + vector.create(0.3, 0.2, 0), 0.9)
        end
        function on_return() end";
    let folder = Folder::new("kept");
    folder.write("cube.glb", &cube(6));
    folder.write("walker.luau", WALKER.as_bytes());
    folder.write("breaks.luau", breaks.as_bytes());
    let assets = [
        ("cube", "cube.glb"),
        ("walker", "walker.luau"),
        ("breaks", "breaks.luau"),
    ];
    let body = |seed: u32| {
        plates(
            "parts 16 reach 48\n  remember",
            &format!(
                "entity 11 \"Wall\"\n  position 24 1.5 13\n  scale 4 3 0.3\n  model cube\n  \
                 collider box 1 1 1 static\n  script breaks\n  \
                 breakable chunks 40 held bottom seed {seed}\n\
                 entity 12 \"Crate\"\n  position 24 0.5 3\n  model cube\n  script breaks\n  \
                 collider box 1 1 1 dynamic 40\n  breakable chunks 10 strength 1500\n"
            ),
        )
    };
    let level = folder.level("world", &assets, &body(1));
    let data = folder.0.join("data");
    let mut game = play(&level, &data);
    // Until everything lies still.
    wait(&mut game, 400);
    let look = |game: &Game| ["Wall", "Crate"].map(|name| pieces(game, name).unwrap());
    let same = |a: &[Vec<Vec3>; 2], b: &[Vec<Vec3>; 2]| {
        for (a, b) in a.iter().flatten().zip(b.iter().flatten()) {
            assert!((*a - *b).length() < 0.02, "{a:?} {b:?}");
        }
    };
    let before = look(&game);
    let places = ["Wall", "Crate"].map(|name| position(&game, name));
    walk(&mut game, 400.0);
    assert_eq!(game.world().find_by_name("Wall"), None);
    walk(&mut game, -390.0);
    same(&look(&game), &before);
    game.save().unwrap();
    drop(game);

    let mut game = play(&level, &data);
    same(&look(&game), &before);
    wait(&mut game, 60);
    same(&look(&game), &before);
    for (name, place) in ["Wall", "Crate"].into_iter().zip(places) {
        assert!((position(&game, name) - place).length() < 0.02);
    }
    drop(game);

    // Other pieces, for which the saved ones say nothing.
    let level = folder.level("world", &assets, &body(2));
    let mut game = play(&level, &data);
    assert_eq!(pieces(&game, "Wall"), None);
    let log = game.world_mut().take_log();
    let told = |(_, line): &(_, String)| line.contains("other pieces now");
    assert!(log.iter().any(told), "{log:?}");
    same(
        &[Vec::new(), pieces(&game, "Crate").unwrap()],
        &[Vec::new(), before[1].clone()],
    );
}

#[test]
fn a_level_says_which_model_cannot_break() {
    let folder = Folder::new("open");
    folder.write("open.glb", &cube(3));
    let body = format!(
        "{FLOOR}entity 1 \"Shell\"\n  model open\n  collider box 1 1 1 static\n  \
         breakable chunks 9 held bottom\n"
    );
    let level = folder.level("open", &[("open", "open.glb")], &body);
    let project = Project::open(&level).unwrap();
    let error = Game::new(project, GameOptions::default()).err().unwrap();
    assert!(
        error.contains("model `open`: it cannot break: the surface has a hole"),
        "{error}"
    );
}

#[test]
fn things_that_scripts_spawn_can_break_too() {
    let rain = "
        function start()
            for i = 1, 3 do world.spawn('crate', vector.create(i * 3 - 6, 9, 0), { scale = vector.one * 0.8 }) end
        end";
    let body = "prefab crate\n  node 1 \"Crate\"\n    model cube\n    \
                collider box 1 1 1 dynamic 30\n    breakable chunks 12 strength 100\n    tags crate\n\
                entity 1 \"Cloud\"\n  script rain\n";
    let (_folder, mut game) = game("rain", &[("rain", rain)], body);
    step(&mut game);
    assert_eq!(game.world().find_by_tag("crate").len(), 3);
    wait(&mut game, 110);
    let crates = game.world().find_by_tag("crate");
    let picture = game.picture();
    for id in crates {
        let shown = picture.models.iter().find(|m| m.entity == id).unwrap();
        assert!(shown.pose.is_some());
    }
}

/// `FORGE_WORLD_PICTURE` names a folder to keep the images in.
#[test]
fn a_wall_looks_the_same_until_it_falls_apart() {
    let hand = "
        function start()
            local wall = world.find('Wall')
            -- Enough to crack it, not to part anything.
            task.delay(0.2, function() wall:strike(60, vector.create(0.3, 1.6, 0.15)) end)
            task.delay(0.5, function() wall:strike(1500, vector.create(0.3, 1.6, 0.15), 0.9) end)
        end";
    let body = format!(
        "world\n  sky-ambient 0.4\n  sun -0.4 -1 -0.6 color 1 1 1 intensity 3 shadows\n\
         {WALL} color 0.9 0.8 0.2\n\
         entity 2 \"Hand\"\n  script hand\n\
         entity 3 \"Camera\"\n  position 0 1.6 5\n  camera fov 50 near 0.1 far 100\n"
    );
    let (_folder, mut game) = game("looks", &[("hand", hand)], &body);
    let mut capture = SceneCapture::new().unwrap();
    let mut show = Show::default();
    let (width, height) = (640, 400);
    game.set_window(width as usize, height as usize);
    let mut draw = |game: &Game, name: &str| {
        show.sync(game, capture.renderer_mut()).unwrap();
        let notes = show.take_notes();
        assert!(notes.is_empty(), "{notes:?}");
        let picture = game.picture();
        let image = show
            .frame(&picture, 0.0, |frame| {
                capture.capture_with(frame, width, height, |_, _| Ok(()))
            })
            .unwrap();
        if let Some(folder) = std::env::var_os("FORGE_WORLD_PICTURE") {
            let mut data = format!("P6 {width} {height} 255\n").into_bytes();
            data.extend(image.rgba.chunks(4).flat_map(|pixel| &pixel[..3]));
            let path = std::path::Path::new(&folder).join(format!("{name}.ppm"));
            std::fs::write(path, data).unwrap();
        }
        image
    };
    let differs = |a: &[u8], b: &[u8]| {
        let far = |(a, b): (&[u8], &[u8])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 24);
        a.chunks(4).zip(b.chunks(4)).filter(|p| far(*p)).count()
    };
    wait(&mut game, 5);
    let whole = draw(&game, "whole");
    wait(&mut game, 15);
    assert!(number(&game, "Wall", "share") > 0.0);
    let cracked = draw(&game, "cracked");
    assert_eq!(differs(&whole.rgba, &cracked.rgba), 0);
    wait(&mut game, 40);
    let open = draw(&game, "open");
    assert!(differs(&whole.rgba, &open.rgba) > 4000);
}

#[test]
fn scripts_hear_what_is_wrong_with_a_blow() {
    let wrong = "
        local here = vector.create(0, 0, 0)
        local function refused(part, run, ...)
            local fine, why = pcall(run, ...)
            assert(not fine and string.find(tostring(why), part, 1, true), tostring(why))
        end
        function fixed_update()
            local wall = world.find('Wall')
            refused('the impulse', wall.strike, wall, 0)
            refused('the impulse', wall.strike, wall, 0 / 0)
            refused('the reach', wall.strike, wall, 10, here, -1)
            refused('the radius', world.blast, here, 0, 10)
            refused('the radius', world.blast, here, 5000, 10)
            refused('the speed', world.blast, here, 5, 10, 1 / 0)
            assert(wall.broken == 0 and entity.broken == nil)
            entity:set('done', 1)
        end
        function frame_update()
            refused('fixed steps', world.blast, here, 5, 10)
        end";
    let body = format!("{WALL}\nentity 2 \"Other\"\n  script wrong\n");
    let (_folder, mut game) = game("wrong", &[("wrong", wrong)], &body);
    wait(&mut game, 5);
    assert_eq!(number(&game, "Other", "done"), 1.0);
}

#[test]
fn a_broken_wall_is_a_way_in_the_next_step() {
    let bomb = "function on_event() world.blast(vector.create(0, 0.8, 0.5), 2, 900, 9) end";
    let body = "world\n  size 60 20 60\n  navigation radius 0.3 height 1.8 climb 0.35 slope 50\n\
        entity 1 \"Wall\"\n  position 0 1.5 0\n  scale 5 3 0.06\n  model cube\n  \
        collider box 1 1 1 static\n  breakable shards 60 strength 200 held top\n\
        entity 2 \"Strip\"\n  position 0 0.01 0\n  collider box 5 0.02 30 static\n\
        entity 3 \"Bomb\"\n  script bomb\n";
    let folder = Folder::new("at-once");
    folder.write("cube.glb", &cube(6));
    folder.write("bomb.luau", bomb.as_bytes());
    let assets = [("cube", "cube.glb"), ("bomb", "bomb.luau")];
    let level = folder.level("at-once", &assets, body);
    // Where the game waits for what it needs, and where most is built beside it.
    for smooth in [false, true] {
        let options = GameOptions {
            smooth,
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        let (from, to) = (Vec3::new(0.0, 0.0, 9.0), Vec3::new(0.0, 0.0, -9.0));
        let way = |game: &Game| game.world().path(from, to, None);
        let begun = std::time::Instant::now();
        while !way(&game).is_ok_and(|way| way.points.len() > 1) {
            assert!(begun.elapsed().as_secs() < 60, "there is no ground");
            std::thread::sleep(std::time::Duration::from_millis(2));
            let _ = game.frame(STEP).unwrap();
        }
        wait(&mut game, 5);
        assert!(!way(&game).unwrap().complete);
        let event = game_script::Event {
            name: "now".to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        };
        game.send_event(Some(3), event);
        let whole = |game: &Game| pieces(game, "Wall").is_none();
        for _ in 0..5 {
            if whole(&game) {
                step(&mut game);
            }
        }
        assert!(!whole(&game));
        step(&mut game);
        let through = way(&game).unwrap();
        assert!(through.complete, "smooth {smooth}: {through:?}");
    }
}
