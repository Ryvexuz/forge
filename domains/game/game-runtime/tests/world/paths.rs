//! Roads, what stands along them, and what moves on them.

use std::path::{Path, PathBuf};

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_runtime::world::{Game, LoadedLevel, Project};
use game_script::{GameHost as _, NavHost as _, PathHost as _, Ray, ScriptValue};
use live_link::level_document::{Content, InRow, Lies};

use crate::land::{height, level_with};
use crate::support::{Folder, cube, position, start, step, wait};

/// A level on a hill of 100 by 100 metres that is 10 m high in the middle.
pub fn level(folder: &Folder, scripts: &[(&str, &str)], body: &str) -> PathBuf {
    folder.write("cube.glb", &cube(6));
    let mut assets = vec![("cube", "cube.glb".to_owned())];
    for (name, text) in scripts {
        folder.write(&format!("{name}.luau"), text.as_bytes());
        assets.push((*name, format!("{name}.luau")));
    }
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (*n, p.as_str())).collect();
    let side = 26;
    let rows = (0..side).map(|row| {
        let heights = (0..side).map(|column| {
            let [x, z] = [column, row].map(|n| f64::from(n) * 4.0 - 50.0);
            format!("{:.3}", hill(x, z))
        });
        format!("  row {row} {}\n", heights.collect::<Vec<_>>().join(" "))
    });
    let text = format!(
        "world\n  size 100 100 100\n  navigation radius 0.4 height 1.8 climb 0.4 slope 50\n\
         terrain\n  size 100\n  layer Grass\n  layer Gravel\n  heights {side} {side}\n{}\
         prefab post\n  node 1 \"Post\"\n    collider box 0.2 2 0.2 static\n  \
         node 2 \"Light\"\n    parent 1\n    position 0 1 0\n    light point 5\n{body}",
        rows.collect::<String>()
    );
    folder.level("roads", &assets, &text)
}

/// A level with what its paths put into it.
fn loaded(path: &Path) -> LoadedLevel {
    let name = path.file_stem().unwrap().to_str().unwrap();
    Project::open(path).unwrap().load(name).unwrap()
}

fn hill(x: f64, z: f64) -> f64 {
    10.0 * (-(x * x + z * z) / 800.0).exp()
}

/// What is below a place, and how high.
pub fn below(game: &Game, x: f32, z: f32) -> (String, f32) {
    let ray = Ray {
        origin: Vec3::new(x, 60.0, z),
        direction: -Vec3::Y,
        max_distance: 100.0,
        ignore: None,
    };
    let hit = game.world().raycast(ray).unwrap();
    let name = game.world().name(hit.entity).unwrap_or_default();
    (name, hit.point.y)
}

const HIGHWAY: &str = "entity 1 \"Highway\"
  path width 6
  point -45 4 0
  point 0 4 0
  point 45 4 0
";

/// The hill is cut, the road is where the path is, and both ends of the cut meet the hill.
#[test]
fn a_road_shapes_the_ground_and_lies_on_it() {
    let folder = Folder::new("paths-shape");
    let body = format!("{HIGHWAY}  road shape 5 wider 1 paint Gravel\n");
    let path = level(&folder, &[], &body);
    let game = start(&path);
    for x in [-40.0, -21.3, 0.0, 13.7, 44.0] {
        for z in [-2.9, 0.0, 1.4] {
            let (name, y) = below(&game, x, z);
            assert_eq!(name, "Highway road", "{x} {z}");
            assert!((y - 4.0).abs() < 0.03, "{x} {z}: {y}");
        }
        let (name, y) = below(&game, x, 3.6);
        assert_ne!(name, "Highway road");
        assert!((3.8..4.0).contains(&y), "{x}: {y}");
    }
    let (_, top) = below(&game, 0.0, 14.0);
    let hill = hill(0.0, 14.0) as f32;
    assert!((top - hill).abs() < 0.2, "{top} and {hill}");
    let document = loaded(&path).document;
    let mix = document.terrain.as_ref().unwrap().mix.as_ref().unwrap();
    let middle = (mix.nrows / 2 * mix.ncols + mix.ncols / 2) * 2;
    assert_eq!(mix.shares[middle..middle + 2], [0, 255]);
    assert_eq!(mix.shares[..2], [255, 0]);
}

/// The second coordinates of a road are metres, and go on from one piece to the next, so that stones do too.
#[test]
fn roads_have_coordinates_in_metres() {
    let folder = Folder::new("paths-metres");
    let path = level(&folder, &[], &format!("{HIGHWAY}  road free\n"));
    let loaded = loaded(&path);
    let mut spans = Vec::new();
    // Models that no file has. The level also has one from a file.
    for (name, model) in loaded
        .models
        .iter()
        .filter(|(name, _)| name.starts_with('('))
    {
        let parts = model.document.meshes.iter().flat_map(|m| &m.primitives);
        let at: Vec<[f32; 2]> = parts.flat_map(|p| p.texcoords_1.clone()).collect();
        assert!(!at.is_empty(), "{name}");
        // Six metres wide, and as thick as roads are on both sides of that.
        let wide = at.iter().map(|[u, _]| u.abs()).fold(0.0, f32::max);
        assert!((3.0..4.0).contains(&wide), "{wide}");
        let far = at.iter().map(|[_, v]| -v);
        let ends = far.fold([f32::MAX, f32::MIN], |[l, h], v| [l.min(v), h.max(v)]);
        spans.push(ends);
    }
    spans.sort_by(|a, b| a[0].total_cmp(&b[0]));
    assert!(spans.len() > 1, "{spans:?}");
    for pair in spans.windows(2) {
        assert!((pair[0][1] - pair[1][0]).abs() < 0.01, "{spans:?}");
    }
    let (first, last) = (spans[0][0], spans[spans.len() - 1][1]);
    assert!(first.abs() < 1.0 && (last - 90.0).abs() < 1.0, "{spans:?}");
}

/// Nowhere does the ground look out of a road that follows it, and nowhere is that far above.
#[test]
fn a_road_that_follows_the_ground_covers_it() {
    let folder = Folder::new("paths-follow");
    let body = "entity 1 \"Trail\"
  path closed width 3
  point -30 0 -20
  point 5 0 -9
  point 30 0 -25
  point 20 0 30
  point -20 0 25 width 5
  road follow
";
    let path = level(&folder, &[], body);
    let ground = loaded(&path).ground.unwrap();
    let mut game = start(&path);
    let world = game.world_mut();
    let length = world.path_length(1).unwrap();
    let steps = (length / 0.37) as usize;
    let mut most = 0.0_f32;
    for n in 0..steps {
        let along = n as f64 * 0.37;
        let spot = world.path_at(1, along).unwrap();
        let right = spot.forward.cross(spot.up);
        for side in [-0.48, -0.2, 0.05, 0.33, 0.48] {
            let at = spot.at + right * (side * spot.width);
            let ray = |x: f32, z: f32| Ray {
                origin: Vec3::new(x, 60.0, z),
                direction: -Vec3::Y,
                max_distance: 100.0,
                ignore: None,
            };
            let hit = world.raycast(ray(at.x, at.z)).unwrap();
            let name = world.name(hit.entity).unwrap_or_default();
            assert_eq!(name, "Trail road", "{along} {side}: {at:?}");
            let (u, v) = (
                (at.x / ground.size + 0.5) * (ground.columns - 1) as f32,
                (at.z / ground.size + 0.5) * (ground.rows - 1) as f32,
            );
            let (column, row) = (u as usize, v as usize);
            let (u, v) = (u - column as f32, v - row as f32);
            let corner = |x, z| ground.heights[(row + z) * ground.columns + column + x];
            let low = if u + v <= 1.0 {
                corner(0, 0) * (1.0 - u - v) + corner(1, 0) * u + corner(0, 1) * v
            } else {
                corner(1, 1) * (u + v - 1.0) + corner(0, 1) * (1.0 - u) + corner(1, 0) * (1.0 - v)
            };
            most = most.max(hit.point.y - low);
        }
    }
    assert!((0.02..0.2).contains(&most), "{most}");
}

#[test]
fn things_stand_along_a_path() {
    let folder = Folder::new("paths-rows");
    let body = "entity 1 \"Row\"
  path closed
  point -20 12 -20 corner
  point 20 12 -20 corner
  point 20 12 20 corner
  point -20 12 20 corner
  along copy-of post every 10 side -3 up 1
  along model cube every 7 size 2 fit ground upright not-solid
";
    let path = level(&folder, &[], body);
    let document = loaded(&path).document;
    let game = start(&path);
    let of = |prefab: bool| {
        let all = document.entities.iter().filter(|(id, _)| **id > 1);
        let all = all.filter(move |(_, e)| matches!(e.content, Content::Instance(_)) == prefab);
        all.map(|(id, entity)| (*id, entity.transform))
            .collect::<Vec<_>>()
    };
    // Where the path begins is not twice.
    let posts = of(true);
    assert_eq!(posts.len(), 16);
    for (id, at) in &posts {
        let Vec3 { x, y, z } = at.translation;
        assert_eq!(y, 13.0);
        // It goes round to the right, and they are on the left.
        let away = x.abs().max(z.abs());
        assert!((away - 23.0).abs() < 0.01, "{x} {z}");
        let world = game.world();
        assert_eq!(world.subtree(*id).len(), 2);
        assert_eq!(world.property(*id, "path"), Some(ScriptValue::Entity(1)));
    }
    let cubes = of(false);
    assert_eq!(cubes.len(), 23, "160 m by 7");
    for (id, at) in &cubes {
        let Vec3 { x, y, z } = at.translation;
        let ground = hill(f64::from(x), f64::from(z)) as f32;
        assert!((y - ground).abs() < 0.3, "{x} {z}: {y} and {ground}");
        assert_eq!(at.scale, Vec3::ONE * 2.0);
        assert!((at.rotation.rotate_vec(Vec3::Y) - Vec3::Y).length() < 1e-5);
        assert_ne!(below(&game, x, z).0, game.world().name(*id).unwrap());
    }
}

/// A cube every metre is a wall, on both sides of a sharp corner and in a bend.
#[test]
fn a_bent_row_has_no_gaps() {
    let folder = Folder::new("paths-bend");
    let body = "entity 1 \"Wall\"
  path
  point -40 20 -40
  point 0 20 -40 corner
  point 0 20 0
  point 20 20 30
  along model cube every 5
  along model cube every 5 side 1 bend
  along model cube every 5 side -1 bend solid-box
";
    let path = level(&folder, &[], body);
    let document = loaded(&path).document;
    let mut game = start(&path);
    let world = game.world_mut();
    let length = world.path_length(1).unwrap();
    let whole = (length / 5.0).floor() * 5.0;
    let mut along = 0.05;
    while along < whole {
        let spot = world.path_at(1, along).unwrap();
        let right = spot.forward.cross(spot.up);
        for side in [-1.4, -1.0, -0.6, 0.6, 1.0, 1.4] {
            let at = spot.at + right * side;
            let ray = Ray {
                origin: at + Vec3::Y * 5.0,
                direction: -Vec3::Y,
                max_distance: 10.0,
                ignore: None,
            };
            // Between the two walls on the inside of the corner there is a place without any.
            if side > 0.0 && (along - 40.0).abs() < 2.0 {
                continue;
            }
            let hit = world.raycast(ray);
            let hit = hit.unwrap_or_else(|| panic!("nothing at {along} {side}"));
            assert!(
                (hit.point.y - 20.5).abs() < 0.02,
                "{along}: {:?}",
                hit.point
            );
        }
        along += 0.21;
    }
    // They are not entities of their own.
    let path = document.resolve_one(1).unwrap().remove(0);
    let rows = path.components.path.clone().unwrap().rows;
    assert_eq!(rows[1].what, InRow::Model("cube".to_owned()));
    let count = document.entities.len();
    let straight = (length / 5.0) as usize + 1;
    assert_eq!(count - 1 - straight, 2 * (whole / 30.0).ceil() as usize);
}

/// A bridge that scripts build: a road, posts that are prefabs, and a bent rail.
pub const PIER: &str = "prefab pier
  node 1 \"Pier\"
  node 2 \"Deck\"
    parent 1
    position 0 2 0
    path width 4
    point 0 0 0
    point 0 0 -20
    road free
    along copy-of post every 5 side 3
    along model cube every 1 side -2 bend
";

/// What is below a place and how high, or nothing.
pub fn hit(game: &Game, x: f32, y: f32, z: f32) -> Option<(String, f32)> {
    let ray = Ray {
        origin: Vec3::new(x, y, z),
        direction: -Vec3::Y,
        max_distance: 4.0,
        ignore: None,
    };
    let hit = game.world().raycast(ray)?;
    Some((game.world().name(hit.entity)?, hit.point.y))
}

pub fn stands(at: Vec3) -> Transform {
    Transform::new(at, Quat::IDENTITY, Vec3::ONE)
}

#[test]
fn a_path_in_a_copy_that_a_script_makes_has_its_road_and_takes_it_along() {
    let folder = Folder::new("paths-copies");
    // One in the level itself has it as well, and only once.
    let body =
        format!("{PIER}entity 1 \"Pier in the level\"\n  copy-of pier\n  position -20 30 0\n");
    let mut game = start(&level(&folder, &[], &body));
    let roads = |game: &Game| {
        let all = game.world().entities().iter();
        all.filter(|(_, e)| e.name == "Deck road").count()
    };
    assert_eq!(roads(&game), 1);
    assert_eq!(hit(&game, -20.0, 34.0, -10.0).unwrap().0, "Deck road");
    let world = game.world_mut();
    let made = world.spawn("pier", stands(Vec3::new(20.0, 30.0, 0.0)), [].into(), true);
    let pier = made.unwrap().root;
    step(&mut game);
    assert_eq!(roads(&game), 2);
    let there = |game: &Game, x: f32, y: f32| {
        let (name, top) = hit(game, x, y + 4.0, -10.0)?;
        assert_eq!(name, "Deck road");
        assert!((top - y - 2.0).abs() < 0.01, "{top}");
        let (_, top) = hit(game, x - 2.0, y + 4.0, -7.5)?;
        assert!((top - y - 2.5).abs() < 0.01, "a rail: {top}");
        let (name, _) = hit(game, x + 3.0, y + 4.0, -10.0)?;
        assert_eq!(name, "Deck 3");
        Some(())
    };
    there(&game, 20.0, 30.0).unwrap();
    // The light of a post hangs on the post.
    let world = game.world();
    let posts: Vec<_> = (world.subtree(pier).into_iter())
        .filter(|id| world.name(*id).is_some_and(|name| name == "Deck 1"))
        .collect();
    assert_eq!(posts.len(), 2, "the first post and the rail: {posts:?}");
    let post = posts.iter().find(|id| world.subtree(**id).len() == 2);
    let path = world.property(*post.unwrap(), "path");
    let deck = world.parent(*post.unwrap()).unwrap();
    assert_eq!(path, Some(ScriptValue::Entity(deck)));
    assert_eq!(world.parent(deck), Some(pier));

    let to = stands(Vec3::new(20.0, 50.0, 0.0));
    game.world_mut().set_transform(pier, to).unwrap();
    step(&mut game);
    assert_eq!(there(&game, 20.0, 30.0), None);
    there(&game, 20.0, 50.0).unwrap();
    game.world_mut().destroy(pier);
    step(&mut game);
    assert_eq!(roads(&game), 1);
}

#[test]
fn a_road_goes_with_its_path_unless_it_lies_on_the_ground() {
    let folder = Folder::new("paths-moved");
    let mover = r#"
        function start()
            entity:set("said", "")
            local highway = world.find("Highway")
            local ok, why = pcall(function() highway.position = vector.create(0, 1, 0) end)
            assert(not ok)
            entity:set("said", tostring(why))
            -- Where it is already it can stay.
            highway.position = highway.position
            world.find("Bridge").position = vector.create(0, 50, 0)
        end
    "#;
    let body = format!(
        "{HIGHWAY}  road shape 5\nentity 2 \"Bridge\"\n  position 0 30 0\n  path width 4\n  \
         point -10 0 30\n  point 10 0 30\n  road free\n  along copy-of post every 5 side 1\n\
         entity 3 \"Mover\"\n  script mover\nentity 4 \"Lift\"\nentity 5 \"Trail\"\n  parent 4\n  \
         path width 2\n  point -10 0 -30\n  point 10 0 -30\n  road follow\n"
    );
    let mut game = start(&level(&folder, &[("mover", mover)], &body));
    wait(&mut game, 2);
    let said = game.world().property(3, "said");
    let Some(ScriptValue::Text(said)) = said else {
        panic!("{said:?}");
    };
    assert!(said.contains("\"Highway\" cannot be moved"), "{said}");
    assert!(said.contains("lies on the ground"), "{said}");
    assert_eq!(hit(&game, 2.0, 34.0, 30.0), None);
    let (name, y) = hit(&game, 1.0, 53.0, 29.0).unwrap();
    assert_eq!(
        (name.as_str(), (y - 50.0).abs() < 0.01),
        ("Bridge road", true)
    );
    let (name, _) = hit(&game, 0.0, 53.0, 31.0).unwrap();
    assert_eq!(name, "Bridge 3");
    // What it hangs on can move, but the road stays, and that is said once.
    let about = |game: &mut Game| {
        let log = game.world_mut().take_log();
        let about = log
            .into_iter()
            .filter(|(_, text)| text.contains("\"Trail\""));
        about.count()
    };
    assert_eq!(about(&mut game), 0);
    let before = below(&game, 0.0, -30.0);
    assert_eq!(before.0, "Trail road");
    for y in [3.0, 6.0] {
        let to = stands(Vec3::new(0.0, y, 0.0));
        game.world_mut().set_transform(4, to).unwrap();
        wait(&mut game, 2);
    }
    assert_eq!(about(&mut game), 1);
    assert_eq!(below(&game, 0.0, -30.0), before);
}

#[test]
fn walkers_find_their_way_over_a_bridge() {
    let folder = Folder::new("paths-bridge");
    let body = "entity 1 \"Bridge\"
  path width 3
  point -40 0.4 40 corner
  point -20 6 40 corner
  point 20 6 40 corner
  point 40 0.4 40 corner
  road free
entity 2 \"Wall\"
  position 0 4.9 0
  collider box 2 1.9 100 static
entity 3 \"Lower wall\"
  position 0 2 0
  collider box 2 4 100 static
";
    let game = start(&level(&folder, &[], body));
    let world = game.world();
    let (from, to) = (Vec3::new(-44.0, 0.2, 40.0), Vec3::new(44.0, 0.2, 40.0));
    let way = world.path(from, to, None).unwrap();
    assert!(way.complete);
    // Over the hill it would be further.
    let on = way.points.iter().all(|p| (p.z - 40.0).abs() < 1.6);
    assert!(on, "it goes over the bridge: {:?}", way.points);
}

#[test]
fn a_bus_carries_who_stands_on_it_and_a_script_hears_of_the_end() {
    let folder = Folder::new("paths-bus");
    let bus = r#"
        function on_event(name, data)
            if name == "path_end" then
                entity:set("ends", (entity:get("ends") or 0) + 1)
                assert(data.path == world.find("Highway"))
            end
        end
    "#;
    let body = "entity 1 \"Highway\"
  path width 6
  point -20 20 0
  point 0 20 0
  point 0 20 20
entity 2 \"Bus\"
  collider box 4 1 4 kinematic
  rides 1 speed 5 start 4 back turned
  script bus
entity 3 \"Rider\"
  position -16 21.42 0
  collider capsule 0.4 1.8 character 70
";
    let mut game = start(&level(&folder, &[("bus", bus)], body));
    let length = game.world_mut().path_length(1).unwrap();
    step(&mut game);
    let along = game.world().riding(2).unwrap().along;
    assert!((4.0..4.1).contains(&along), "{along}");
    let first = game.world_mut().path_at(1, along).unwrap().at;
    let at = position(&game, "Bus");
    assert!((at - first).length() < 0.02, "{at:?} {first:?}");
    // Where the rider stands on the bus, whichever way that points.
    let seat = |game: &Game| {
        let bus = game.world().transform(2).unwrap();
        let ahead = position(game, "Rider") - bus.translation;
        bus.rotation.conjugate().rotate_vec(ahead)
    };
    wait(&mut game, 19);
    let before = seat(&game);
    wait(&mut game, 100);
    let after = seat(&game);
    assert!((after - before).length() < 0.1, "{before:?} {after:?}");
    let riding = game.world().riding(2).unwrap();
    assert!((riding.along - 14.0).abs() < 0.1, "{riding:?}");
    let spot = game.world_mut().path_at(1, riding.along).unwrap();
    assert!((position(&game, "Bus") - spot.at).length() < 0.1);
    let forward = game.world().transform(2).unwrap().rotation;
    assert!((forward.rotate_vec(-Vec3::Z) - spot.forward).length() < 0.01);
    // To the end and half of the way back.
    let left = length - 14.0 + length / 2.0;
    wait(&mut game, (left / 5.0 * 60.0) as usize);
    let riding = game.world().riding(2).unwrap();
    assert!((riding.along - length / 2.0).abs() < 0.2, "{riding:?}");
    let ends = game.world().property(2, "ends");
    assert_eq!(ends, Some(ScriptValue::Number(1.0)));
}

#[test]
fn a_camera_stays_next_to_the_player_and_looks_there() {
    let folder = Folder::new("paths-rail");
    let body = "entity 1 \"Rail\"
  path
  point -40 15 20
  point 40 15 20
entity 2 \"Camera\"
  camera fov 50 active
  rides 1 speed 12 near player facing
entity 3 \"Hero\"
  position -30 12 0
  tags player
entity 4 \"Far one\"
  position 30 12 -40
  tags other
";
    let mut game = start(&level(&folder, &[], body));
    wait(&mut game, 2);
    assert!((position(&game, "Camera").x + 30.0).abs() < 0.1);
    let mut there = game.world().transform(3).unwrap();
    there.translation.x = 10.0;
    game.world_mut().set_transform(3, there).unwrap();
    let before = position(&game, "Camera").x;
    wait(&mut game, 60);
    let after = position(&game, "Camera").x;
    assert!(
        (11.0..=12.1).contains(&(after - before)),
        "{before} {after}"
    );
    wait(&mut game, 300);
    let camera = game.world().transform(2).unwrap();
    assert!((camera.translation.x - 10.0).abs() < 0.05, "{camera:?}");
    let wanted = (there.translation - camera.translation).normalize();
    let looks = camera.rotation.rotate_vec(-Vec3::Z);
    assert!((looks - wanted).length() < 0.01, "{looks:?} {wanted:?}");
}

#[test]
fn a_patrol_walks_along_its_path_on_the_ground() {
    let folder = Folder::new("paths-patrol");
    let guard = r#"
        local path = world.find("Round")
        function start()
            entity:ride(path, { speed = 3, turned = true })
            local ok, why = pcall(function() entity:ride(path, { turned = true }) end)
            assert(not ok and string.find(tostring(why), "needs a `speed`"), why)
            ok, why = pcall(function() entity:ride(entity, { speed = 1 }) end)
            assert(not ok and string.find(tostring(why), "has no path"), why)
            assert(world.find("Nothing") == nil and entity:path_length() == nil)
        end
        function fixed_update()
            local along, away = path:path_nearest(entity.position)
            local at, forward, up, width = path:path_at(along)
            assert(width == 2 and up.y > 0.99 and math.abs(vector.magnitude(forward) - 1) < 1e-4)
            entity:set("away", away)
            entity:set("round", math.max(entity:get("round") or 0, entity.ride_distance))
        end
    "#;
    let body = "entity 1 \"Round\"
  path closed width 2
  point -15 6 -15
  point 15 6 -15
  point 15 6 15
  point -15 6 15
entity 2 \"Guard\"
  position -15 9 -18
  collider capsule 0.4 1.8 character 70
  script guard
";
    let mut game = start(&level(&folder, &[("guard", guard)], body));
    let length = game.world_mut().path_length(1).unwrap();
    wait(&mut game, 120);
    let mut turns = 0;
    let mut last = 0.0;
    for _ in 0..(length / 3.0 * 60.0) as usize {
        step(&mut game);
        let at = position(&game, "Guard");
        let level = at - Vec3::Y * at.y;
        let along = game.world().riding(2).unwrap().along;
        let spot = game.world_mut().path_at(1, along).unwrap().at;
        let off = level - (spot - Vec3::Y * spot.y);
        assert!(off.length() < 0.3, "{at:?} and {spot:?}");
        let ground = hill(f64::from(at.x), f64::from(at.z)) as f32;
        assert!((at.y - 0.9 - ground).abs() < 0.4, "{at:?} {ground}");
        turns += usize::from(along < last);
        last = along;
    }
    assert_eq!(turns, 1);
}

/// On ground of 2 by 2 km in parts, only what is near of a road is there, and it lies on the ground
/// that it has shaped.
#[test]
fn a_long_road_on_large_ground_comes_in_parts() {
    let folder = Folder::new("paths-wide");
    let y = |x: f32| height(x, 0.0) + 2.0;
    let points: String = (-9..=9)
        .map(|n| n as f32 * 100.0)
        .map(|x| format!("  point {x} {} 0\n", y(x)))
        .collect();
    let body = format!(
        "entity 1 \"Walker\"\n  position -800 {} 0\n  \
         collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n  script walker\n\
         entity 2 \"Eye\"\n  parent 1\n  position 0 2 0\n  camera active\n\
         entity 3 \"Highway\"\n  path width 7\n{points}  road shape 8 wider 1 paint Rock\n  \
         along model cube every 50 side 5 up 0.5\n",
        y(-800.0) + 0.3
    );
    let world = "parts 64 reach 192 far 600\n  wind 0 0 0";
    let path = level_with(&folder, world, &[], &body);
    let mut game = start(&path);
    wait(&mut game, 30);
    let id = game.world().find_by_name("Walker").unwrap();
    let way = Some(ScriptValue::Vec3([40.0, 0.0, 0.0]));
    game.world_mut().set_property(id, "way", way).unwrap();
    let mut most = 0;
    for _ in 0..60 * 30 {
        step(&mut game);
        let at = position(&game, "Walker");
        let along = game.world_mut().path_nearest(3, at).unwrap().0;
        let road = game.world_mut().path_at(3, along).unwrap().at;
        assert!((at.y - road.y).abs() < 0.3, "{at:?} and {road:?}");
        let here = game.world().entities().iter();
        most = most.max(here.filter(|(_, e)| e.name == "Highway road").count());
    }
    let end = position(&game, "Walker");
    assert!(end.x > 300.0, "{end:?}");
    // 1.8 km are 57 pieces.
    assert!((8..24).contains(&most), "{most}");
    let path = loaded(&path).document.resolve_one(3).unwrap().remove(0);
    let road = path.components.path.clone().unwrap().road.unwrap();
    assert_eq!(road.lies, Lies::Shape(8.0));
}
