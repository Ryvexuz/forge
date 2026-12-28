//! What grows on the ground and is in the way.

use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, STEP, Saves, Show};
use game_script::{
    GameHost as _, NavHost as _, PlantFound, PlantHost as _, Ray, ScriptValue, Walking,
};
use gpu::scene::{CapturedImage, Press, Quality, SceneCapture, SceneStats, Smoothing};
use live_link::land::Land;
use live_link::level::TerrainHeightfield;
use live_link::level_document::{Asset, AssetKind, LevelDocument, Terrain};

use crate::support::{Folder, cube, position, start, wait};

/// Metres along a side.
const SIDE: f32 = 256.0;

const SCRIPT: &str = r#"
local P = parameters({ goes = false, to = vector.zero })
function control(dt)
    local way = entity:get("way")
    if way then
        entity.velocity = way + vector.create(0, entity.velocity.y, 0)
    end
end
function start()
    if P.goes then entity:walk_to(P.to, { speed = 6 }) end
end
"#;

/// Flat ground with thick trunks close together, in the level itself or in a file.
fn wood(folder: &Folder, wide: bool, walker: &str) -> Game {
    start(&wood_level(folder, wide, walker))
}

pub fn wood_level(folder: &Folder, wide: bool, walker: &str) -> std::path::PathBuf {
    folder.write("walker.luau", SCRIPT.as_bytes());
    folder.write("cube.glb", &cube(6));
    let mut assets = vec![("walker", "walker.luau"), ("cube", "cube.glb")];
    let mut ground = format!("terrain\n  size {SIDE}\n");
    if wide {
        let path = folder.0.join("wide.land");
        Land::build(&path, 2, 1, |_, _, _| {}).unwrap();
        assets.push(("wide", "wide.land"));
        ground += "  file wide\n";
    }
    ground += "  layer Moss\n  plant Pine model cube on Moss every 5 size 1 1 solid 1 6\n";
    let body = format!(
        "world\n  remember\n  size {SIDE} 100 {SIDE}\n  navigation radius 0.4 height 1.8 climb 0.35 slope 50\n\
         {ground}entity 1 \"Walker\"\n  position 0 0.1 0\n  \
         collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n  script walker\n{walker}\
         entity 2 \"Eye\"\n  parent 1\n  position 0 2 0\n  camera fov 60 near 0.1 far 500 active\n"
    );
    folder.level("wood", &assets, &body)
}

/// How far it is to the next trunk along x, from a place a metre above the ground.
fn next(game: &Game, x: f32, z: f32) -> Option<f32> {
    let ray = Ray {
        origin: Vec3::new(x, 1.0, z),
        direction: Vec3::new(1.0, 0.0, 0.0),
        max_distance: 30.0,
        ignore: None,
    };
    game.world().raycast(ray).map(|hit| hit.distance)
}

#[test]
fn trunks_stop_whoever_runs_into_them() {
    for wide in [false, true] {
        let folder = Folder::new(&format!("plants-stop-{wide}"));
        let mut game = wood(&folder, wide, "");
        wait(&mut game, 5);
        // Most lines through the wood meet one of them, and always the same one.
        let lines: Vec<_> = (0..40)
            .map(|n| next(&game, 20.0, n as f32 - 20.0))
            .collect();
        assert!(lines.iter().flatten().count() > 30, "{lines:?}");
        let id = game.world().find_by_name("Walker").unwrap();
        let way = Some(ScriptValue::Vec3([5.0, 0.0, 0.0]));
        // From the middle of the ground, until one is hit head on.
        let from = position(&game, "Walker");
        let free = next(&game, from.x + 0.5, from.z).unwrap() + 0.5;
        game.world_mut().set_property(id, "way", way).unwrap();
        wait(&mut game, (free / 5.0 * 60.0) as usize);
        let at = position(&game, "Walker");
        assert!(
            at.x - from.x < free && at.x - from.x > free - 1.0,
            "{at:?} is not {free} m on"
        );
        assert!(at.y.abs() < 0.2);
    }
}

#[test]
fn walkers_find_a_way_between_the_trunks() {
    for wide in [false, true] {
        let folder = Folder::new(&format!("plants-way-{wide}"));
        let to = "  walker speed 6\n  param goes bool true\n  param to vec3 60 0 45\n";
        let mut game = wood(&folder, wide, to);
        let id = game.world().find_by_name("Walker").unwrap();
        let mut steps = 0;
        while game.world().walking(id) != Walking::Arrived {
            wait(&mut game, 30);
            steps += 30;
            let at = position(&game, "Walker");
            assert!(steps < 60 * 25, "still at {at:?}, wide: {wide}");
        }
        let at = position(&game, "Walker");
        let far = (at - Vec3::new(60.0, at.y, 45.0)).length();
        // The goal itself may be in a trunk.
        assert!(far < 2.0, "{far} m away at {at:?}");
    }
}

/// How far a ray gets towards the middle of a tree, from three metres beside it.
pub fn beside(game: &Game, tree: &PlantFound) -> Option<f32> {
    next(game, tree.at.x - 3.0, tree.at.z).filter(|far| *far < 3.0)
}

pub fn trees(game: &mut Game, at: Vec3, radius: f32) -> Vec<PlantFound> {
    let found = game.world_mut().plants_near(at, radius, Some("Pine"));
    found.unwrap()
}

#[test]
fn a_tree_that_was_felled_stays_away() {
    for wide in [false, true] {
        let folder = Folder::new(&format!("plants-fell-{wide}"));
        let level = wood_level(&folder, wide, "");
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
        let around = Vec3::new(12.0, 0.0, 9.0);
        let before = trees(&mut game, around, 12.0);
        assert!((12..=25).contains(&before.len()), "{before:?}");
        let away = |tree: &PlantFound| (tree.at.x - around.x).hypot(tree.at.z - around.z);
        assert!(before.is_sorted_by(|a, b| away(a) <= away(b)));
        assert!(
            before
                .iter()
                .all(|tree| away(tree) < 12.0 && tree.size == 1.0)
        );
        let side = Vec3::new(2.2, 0.0, 0.0);
        let way = |game: &Game, tree: &PlantFound| {
            let path = game.world().path(tree.at - side, tree.at + side, None);
            let path = path.unwrap();
            let legs = path.points.windows(2).map(|leg| (leg[1] - leg[0]).length());
            legs.sum::<f32>()
        };
        // One with no others close to it, so that somebody can walk around it.
        let free = |tree: &PlantFound| {
            let others = before.iter().filter(|other| *other != tree);
            let gaps = others.map(|other| (other.at - tree.at).length());
            gaps.fold(f32::MAX, f32::min) > 4.6
        };
        let index = before.iter().position(free).unwrap();
        let tree = before[index].clone();
        let mut left = before.clone();
        left.remove(index);
        // It is a metre thick on each side.
        let far = beside(&game, &tree).unwrap();
        assert!((far - 2.0).abs() < 0.01, "{far}");
        // What walkers go by is made while the game goes on.
        let mut around_it = way(&game, &tree);
        for _ in 0..100 {
            if around_it > 4.7 {
                break;
            }
            wait(&mut game, 1);
            around_it = way(&game, &tree);
        }
        assert!(around_it > 4.7, "{around_it}, wide: {wide}, {tree:?}");

        let world = game.world_mut();
        assert!(world.clear_plants(tree.at, 0.1, Some("Oak")).is_err());
        assert!(world.clear_plants(tree.at, 0.0, None).is_err());
        let gone = world.clear_plants(tree.at, 0.1, Some("Pine")).unwrap();
        assert_eq!(gone, std::slice::from_ref(&tree));
        let again = world.clear_plants(tree.at, 0.1, Some("Pine")).unwrap();
        assert!(again.is_empty());
        let check = |game: &mut Game| {
            assert_eq!(beside(game, &tree), None, "wide: {wide}");
            assert!(beside(game, &left[0]).is_some());
            assert_eq!(trees(game, around, 12.0), left);
            for _ in 0..100 {
                wait(game, 1);
                if (1.0..4.5).contains(&way(game, &tree)) {
                    return;
                }
            }
            let way = way(game, &tree);
            panic!("walkers still go around it: {way}, wide: {wide}");
        };
        check(&mut game);
        game.save().unwrap();
        drop(game);
        check(&mut play());
    }
}

/// A game that looks down on a few kinds of plants, and how many it draws.
struct Seen {
    show: Show,
    capture: SceneCapture,
}

impl Seen {
    fn new() -> Self {
        Self {
            show: Show::default(),
            capture: SceneCapture::new().unwrap(),
        }
    }

    /// For a game that has been started before. Its compressed pictures, which look a little
    /// different, are there from the beginning and do not come at any time.
    fn again(game: &Game) -> Self {
        let mut before = Self::new();
        before.draw(game);
        while before.capture.renderer().is_compressing() {
            std::thread::sleep(Duration::from_millis(10));
        }
        Self::new()
    }

    fn draw(&mut self, game: &Game) -> (SceneStats, CapturedImage) {
        let Self { show, capture } = self;
        show.sync(game, capture.renderer_mut()).unwrap();
        let image = show.frame(&game.picture(), 0.0, |frame| capture.capture(frame, 96, 64));
        assert_eq!(show.take_notes(), [""; 0]);
        (capture.renderer().stats(), image.unwrap())
    }

    /// Draws until all that is missing has grown, a frame at a time.
    fn settle(&mut self, game: &Game) -> (SceneStats, CapturedImage) {
        let begin = Instant::now();
        while (self.show).follow_ground(game.picture().view.eye, self.capture.renderer_mut()) {
            assert!(begin.elapsed() < Duration::from_secs(30), "it never ends");
            std::thread::sleep(Duration::from_millis(1));
        }
        self.draw(game)
    }
}

fn garden(folder: &Folder, size: f32, plants: &str, eye: [f32; 3]) -> std::path::PathBuf {
    garden_with(folder, size, plants, eye, "")
}

fn garden_with(
    folder: &Folder,
    size: f32,
    plants: &str,
    eye: [f32; 3],
    things: &str,
) -> std::path::PathBuf {
    folder.write("cube.glb", &cube(6));
    folder.write("walker.luau", SCRIPT.as_bytes());
    let [x, y, z] = eye;
    let body = format!(
        "world\n  size {size} 100 {size}\nterrain\n  size {size}\n  layer Moss\n  layer Sand\n{plants}  \
         mix 2 2\n  mix-row 0 ff0000ff\n  mix-row 1 ff0000ff\n\
         entity 1 \"Eye\"\n  position {x} {y} {z}\n  rotation-degrees -90 0 0\n  \
         camera fov 90 near 0.1 far 500 active\n{things}"
    );
    let assets = [("walker", "walker.luau"), ("cube", "cube.glb")];
    folder.level("garden", &assets, &body)
}

#[test]
fn the_first_picture_shows_all_that_grows() {
    let folder = Folder::new("plants-first");
    let bare = start(&garden(&folder, 64.0, "", [0.0, 20.0, 0.0]));
    let plants = "  plant Block model cube every 4 size 0.5 0.5 color 1 0.1 0.1 reach 60\n  \
                  plant Grass on Moss every 0.4 size 0.3 0.6 reach 60\n";
    let game = start(&garden(&folder, 64.0, plants, [0.0, 20.0, 0.0]));
    let mut seen = Seen::again(&game);
    let (stats, empty) = seen.draw(&bare);
    assert_eq!((stats.plants, stats.blades), (0, 0));

    let (stats, image) = seen.draw(&game);
    // 60 by 40 metres are in view, and one side of them has little moss.
    assert!((100..=200).contains(&stats.plants), "{stats:?}");
    assert!((6_000..13_000).contains(&stats.blades), "{stats:?}");
    assert_ne!(empty.rgba, image.rgba);
    let (again, same) = seen.settle(&game);
    assert_eq!((again.plants, again.blades), (stats.plants, stats.blades));
    assert!(
        same.rgba == image.rgba,
        "the first picture is like the next"
    );
    // And nothing of it is left on other ground.
    let (stats, last) = seen.draw(&bare);
    assert_eq!((stats.plants, stats.blades), (0, 0));
    assert!(last.rgba == empty.rgba);
}

/// The same colour everywhere, without any light.
fn paint(color: &str, blend: &str) -> String {
    format!(
        r#"{{ "format": "material", "version": 1, "unlit": true, "blend": "{blend}", "nodes": [],
        "output": {{ "set": {{ "color": [{color}] }} }} }}"#
    )
}

#[test]
fn plants_wear_materials_of_the_level_near_and_far() {
    let folder = Folder::new("plants-dressed");
    folder.write("red.bsmat", paint("1, 0, 0", "solid").as_bytes());
    folder.write("glass.bsmat", paint("0, 0, 1", "blended").as_bytes());
    let level = |worn: &str, height: f32| {
        let plants = format!("  plant Block model cube every 4 size 0.5 0.5 reach 400{worn}\n");
        let garden = garden(&folder, 128.0, &plants, [0.0, height, 0.0]);
        let mut text = std::fs::read_to_string(&garden).unwrap();
        for name in ["red", "glass"] {
            let file = format!("{name}.bsmat");
            let asset = Asset::from_file(&folder.0, AssetKind::Material, &file).unwrap();
            text += &format!(
                "\nasset {name} material \"{}\"\n  sha256 {}\n  bytes {}\n",
                asset.path, asset.sha256, asset.bytes
            );
        }
        std::fs::write(&garden, text).unwrap();
        garden
    };
    // How many pixels are clearly red.
    let red = |image: &CapturedImage| {
        let pixels = image.rgba.as_chunks::<4>().0.iter();
        pixels
            .filter(|[r, g, b, _]| *r > 90 && *g < *r / 3 && *b < *r / 3)
            .count()
    };
    let mut seen = Seen::new();
    let mut settled = |game: &Game| {
        seen.settle(game);
        let begin = Instant::now();
        while seen.show.wardrobe().waits(seen.capture.renderer()) {
            assert!(begin.elapsed() < Duration::from_secs(60), "no shaders");
            seen.draw(game);
            std::thread::sleep(Duration::from_millis(5));
        }
        seen.settle(game)
    };
    // From 100 metres they are flat pictures.
    for height in [10.0, 100.0] {
        let (stats, plain) = settled(&start(&level("", height)));
        assert!(stats.plants > 5, "{stats:?}");
        assert_eq!(red(&plain), 0);
        let (_, worn) = settled(&start(&level(" material red", height)));
        assert!(red(&worn) > 20, "{height}: {}", red(&worn));
    }
    let wrong = Project::open(&level(" material red on \"Bark\"", 10.0));
    let wrong = wrong.err().unwrap().to_string();
    assert!(
        wrong.contains("model `cube` has no material `Bark`"),
        "{wrong}"
    );
    // One that blends stays off, and that is said once.
    let game = start(&level(" material glass", 10.0));
    let Seen { show, capture } = &mut seen;
    show.sync(&game, capture.renderer_mut()).unwrap();
    show.sync(&game, capture.renderer_mut()).unwrap();
    let notes = show.take_notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("because `glass` blends"), "{notes:?}");
}

#[test]
fn plants_come_and_go_with_whoever_looks() {
    let folder = Folder::new("plants-follow");
    let plants = "  plant Block model cube every 4 size 0.5 0.5 reach 40\n";
    let level = |x: f32| garden(&folder, 1_000.0, plants, [x, 20.0, 0.0]);
    let there = start(&level(300.0));
    let count = Seen::new().draw(&there).0.plants;
    assert!(count > 50, "{count}");

    let here = start(&level(-300.0));
    let mut seen = Seen::new();
    assert!(seen.draw(&here).0.plants > 50);
    // Somebody far away looks at the same level.
    let mut picture = here.picture();
    picture.view = there.picture().view;
    let Seen { show, capture } = &mut seen;
    let mut look = |show: &mut Show| {
        show.frame(&picture, 0.0, |frame| capture.capture(frame, 96, 64))
            .unwrap();
        capture.renderer().stats().plants
    };
    assert_eq!(look(show), 0);
    let eye = picture.view.eye;
    let begin = Instant::now();
    while show.follow_ground(eye, capture.renderer_mut()) {
        assert!(begin.elapsed() < Duration::from_secs(30), "it never ends");
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut look = |show: &mut Show| {
        show.frame(&picture, 0.0, |frame| capture.capture(frame, 96, 64))
            .unwrap();
        capture.renderer().stats().plants
    };
    assert_eq!(look(show), count);
}

#[test]
fn a_brush_moves_only_the_plants_under_it() {
    let folder = Folder::new("plants-brush");
    let plants = "  plant Block model cube every 4 size 0.5 0.5 reach 60\n  \
                  plant Grass every 0.5 size 0.3 0.6 reach 40\n";
    let level = garden(&folder, 64.0, plants, [0.0, 20.0, 0.0]);
    let mut game = start(&level);
    // Glare spreads a little of the light of a hill over the whole picture, and this is about plants.
    let quality = Quality {
        bloom: false,
        ..game.quality()
    };
    game.set_quality(quality);
    let mut seen = Seen::again(&game);
    let (before, first) = seen.draw(&game);
    let mut terrain = LevelDocument::load_from_path(&level)
        .unwrap()
        .terrain
        .unwrap();
    let points = 33;
    let mut heights = vec![0.0; points * points];
    let flat = |heights: &[f32]| TerrainHeightfield {
        ncols: points,
        nrows: points,
        heights: heights.to_vec(),
    };
    terrain.heightfield = Some(flat(&heights));
    let set = |seen: &mut Seen, terrain: &Terrain| {
        let renderer = seen.capture.renderer_mut();
        (seen.show)
            .set_ground(Some(terrain), |_| None, |_| None, renderer)
            .unwrap();
        // The old ones are there until the new ones are.
        let image = (seen.show)
            .frame(&game.picture(), 0.0, |frame| {
                seen.capture.capture(frame, 96, 64)
            })
            .unwrap();
        assert_eq!(seen.capture.renderer().stats().plants, before.plants);
        let begin = Instant::now();
        while (seen.show).follow_ground(game.picture().view.eye, seen.capture.renderer_mut()) {
            assert!(begin.elapsed() < Duration::from_secs(30), "it never ends");
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(image);
        (seen.show)
            .frame(&game.picture(), 0.0, |frame| {
                seen.capture.capture(frame, 96, 64)
            })
            .unwrap()
    };
    let same = set(&mut seen, &terrain);
    // The same ground in finer steps, so that light may be rounded the other way in a pixel. The renderer keeps blue
    // in steps of five bits, one of which is 2.5 of 255 here, and red and green in six. On average nothing changes.
    let gaps: [Vec<i32>; 3] = std::array::from_fn(|k| {
        let pairs = same.rgba.iter().zip(&first.rgba).skip(k).step_by(4);
        pairs.map(|(a, b)| i32::from(*a) - i32::from(*b)).collect()
    });
    for (gaps, step) in gaps.iter().zip([1, 1, 3]) {
        assert!(gaps.iter().all(|gap| gap.abs() <= step));
        let mean = gaps.iter().sum::<i32>() as f32 / gaps.len() as f32;
        assert!(mean.abs() < 0.02, "{mean}");
    }
    // A hill in one corner.
    for i in 0..8 {
        for k in 0..8 {
            heights[i * points + k] = 4.0;
        }
    }
    terrain.heightfield = Some(flat(&heights));
    let hill = set(&mut seen, &terrain);
    let far = |image: &CapturedImage| {
        let row = |y: u32| (56..96).map(move |x| image.pixel(x, y));
        (30..64).flat_map(row).collect::<Vec<_>>()
    };
    assert_eq!(far(&hill), far(&same));
    assert_ne!(hill.rgba, same.rgba);
    // Without its line, a kind is gone.
    terrain.plants.truncate(1);
    let renderer = seen.capture.renderer_mut();
    (seen.show)
        .set_ground(Some(&terrain), |_| None, |_| None, renderer)
        .unwrap();
    (seen.show)
        .frame(&game.picture(), 0.0, |frame| {
            seen.capture.capture(frame, 96, 64)
        })
        .unwrap();
    assert_eq!(seen.capture.renderer().stats().blades, 0);
}

#[test]
fn what_a_script_fells_is_out_of_the_picture_at_once() {
    let folder = Folder::new("plants-felled");
    let plants = "  plant Block model cube every 4 size 0.5 0.5 reach 60\n  \
                  plant Grass every 0.5 size 0.3 0.6 reach 40\n";
    let mut game = start(&garden(&folder, 64.0, plants, [0.0, 20.0, 0.0]));
    let mut seen = Seen::new();
    let before = seen.settle(&game).0;
    let world = game.world_mut();
    let block = world.plants_near(Vec3::ZERO, 5.0, None).unwrap()[0].clone();
    assert_eq!(block.kind, "Block", "grass is not told");
    world.clear_plants(block.at, 0.1, Some("Block")).unwrap();
    let after = seen.draw(&game).0;
    assert_eq!(after.plants, before.plants - 1);
    // Everything goes, grass as well, which may take a moment.
    let gone = game
        .world_mut()
        .clear_plants(Vec3::ZERO, 6.0, None)
        .unwrap();
    assert!(gone.len() > 3);
    let last = seen.draw(&game).0;
    assert_eq!(last.plants, after.plants - gone.len() as u32);
    let last = seen.settle(&game).0;
    assert!(last.blades + 300 < before.blades, "{last:?} {before:?}");
    // The level begins again with all of them.
    game.start_level("garden").unwrap();
    game.frame(STEP).unwrap();
    seen.draw(&game);
    let again = seen.settle(&game).0;
    assert_eq!((again.plants, again.blades), (before.plants, before.blades));
}

#[test]
fn whoever_moves_in_grass_leaves_a_path() {
    let folder = Folder::new("plants-path");
    let things = "entity 2 \"Walker\"\n  position 4 0.1 0\n  collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n  \
                  script walker\n\
                  entity 3 \"Log\"\n  position -4 0.31 0\n  collider box 4 0.6 0.6 dynamic 300\n\
                  entity 4 \"Wall\"\n  position 0 0.5 6\n  collider box 2 1 2 static\n";
    let grass = "  plant Grass every 0.25 size 0.3 0.6 reach 60\n";
    let level = |plants: &str| garden_with(&folder, 64.0, plants, [0.0, 9.0, 0.0], things);
    let bare = start(&level(""));
    assert_eq!(bare.picture().presses, []);

    let mut game = start(&level(grass));
    // Single pixels of the first picture are compared with those of a later one, so each has to stand alone.
    game.set_smoothing(Some(Smoothing::Samples));
    let mut seen = Seen::new();
    seen.capture.renderer_mut().set_stills(false);
    wait(&mut game, 30);
    // The walker is one disc, the log is a row of them, and the wall is not in it: it was built there.
    let all = game.picture().presses;
    let (log, walker): (Vec<&Press>, Vec<&Press>) = all.iter().partition(|press| press.at[0] < 0.0);
    assert_eq!((walker.len(), log.len()), (1, 7), "{all:?}");
    assert!((walker[0].radius - 0.4).abs() < 1e-3 && walker[0].at[1].abs() < 0.1);
    let ends = log.iter().map(|press| press.at[0]);
    let (low, high) = ends.fold((0.0_f32, -9.0_f32), |(a, b), x| (a.min(x), b.max(x)));
    assert!(
        (low + 5.7).abs() < 0.05 && (high + 2.3).abs() < 0.05,
        "{all:?}"
    );
    assert!(
        log.iter()
            .all(|press| press.at[1].abs() < 0.1 && (press.radius - 0.3).abs() < 1e-3)
    );

    let id = game.world().find_by_name("Walker").unwrap();
    let (_, before) = seen.settle(&game);
    let way = Some(ScriptValue::Vec3([0.0, 0.0, -4.0]));
    game.world_mut().set_property(id, "way", way).unwrap();
    for _ in 0..60 {
        wait(&mut game, 1);
        seen.draw(&game);
    }
    let (_, after) = seen.draw(&game);
    // From 9 m up, 64 pixels are 18 m: the walker went from the middle to 4 m above it.
    let changed = |x: std::ops::Range<u32>, y: std::ops::Range<u32>| {
        let spots = y.flat_map(|y| x.clone().map(move |x| (x, y)));
        let gaps = spots.map(|(x, y)| {
            let (a, b) = (before.pixel(x, y), after.pixel(x, y));
            (0..3).map(|k| f64::from(a[k].abs_diff(b[k]))).sum::<f64>()
        });
        gaps.clone().sum::<f64>() / gaps.count() as f64
    };
    let (path, beside) = (changed(61..64, 19..30), changed(72..75, 19..30));
    assert!(
        path > 3.0 * beside + 3.0,
        "{path} on the path, {beside} beside it"
    );
}
