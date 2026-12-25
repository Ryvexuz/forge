//! Figures that lose their strength, fall, lie about and get up again, in whole games.

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Model, Project, Saves};
use game_script::{EntityId, GameHost as _, LimpHost as _, Ray};

use crate::parts::{WALKER, plates, walk};
use crate::support::{Folder, cube, key_and_door, position, start, step, wait};

const FLOOR: &str = "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 200 1 200 static\n";

/// How somebody stands: the origin is in the middle of the body.
pub const GUY: &str = "  model figure animation \"idle\"\n  \
                       collider capsule 0.4 1.8 character 70 friction 0 bounce 0\n";

/// Does what it is told with events.
pub const FALLS: &str = r#"
function on_event(name, data)
    if name == "drop" then entity:go_limp()
    elseif name == "shot" then
        entity:go_limp({ push = vector.create(0, 0, 220), at = entity.position + vector.create(0, 0.5, 0) })
    elseif name == "kicked" then
        entity:go_limp({ push = vector.create(0, 0, -220), at = entity.position + vector.create(0, 0.5, 0) })
    elseif name == "up" then print(entity:get_up(0.4), entity.limp)
    elseif name == "boom" then world.blast(entity.position + vector.create(-1, 0, 0), 5, 900)
    end
end
"#;

fn write(folder: &Folder, scripts: &[(&str, &str)], body: &str) -> std::path::PathBuf {
    let model = std::fs::read(key_and_door().join("models/player.glb")).unwrap();
    folder.write("figure.glb", &model);
    folder.write("cube.glb", &cube(6));
    let mut assets = vec![
        ("figure", "figure.glb".to_owned()),
        ("cube", "cube.glb".to_owned()),
    ];
    for (name, text) in [("falls", FALLS)].iter().chain(scripts) {
        folder.write(&format!("{name}.luau"), text.as_bytes());
        assets.push((*name, format!("{name}.luau")));
    }
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (*n, p.as_str())).collect();
    folder.level("limp", &assets, body)
}

fn game(name: &str, scripts: &[(&str, &str)], body: &str) -> (Folder, Game) {
    let folder = Folder::new(&format!("limp-{name}"));
    let game = start(&write(&folder, scripts, body));
    (folder, game)
}

fn id(game: &Game, name: &str) -> EntityId {
    game.world().find_by_name(name).unwrap()
}

pub fn tell(game: &mut Game, to: &str, name: &str) {
    let to = Some(id(game, to));
    let event = game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(to, event);
}

fn said(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    let text = |(_, line): (_, String)| line.split_once(": ").map(|(_, text)| text.to_owned());
    log.filter_map(text).collect()
}

/// Every corner of a figure in the world, as it is drawn.
pub fn corners(game: &Game, entity: EntityId) -> Vec<Vec3> {
    let picture = game.picture();
    let shown = picture.models.iter().find(|m| m.entity == entity).unwrap();
    static MODEL: std::sync::OnceLock<Model> = std::sync::OnceLock::new();
    let document = &(MODEL.get_or_init(|| {
        let file = std::fs::read(key_and_door().join("models/player.glb")).unwrap();
        Model::new(file, |uri| Err(uri.to_owned())).unwrap()
    }))
    .document;
    let joints = &shown.pose.as_ref().unwrap().joints;
    let apply = |rows: &[[f32; 4]; 3], v: Vec3| {
        let row = |r: &[f32; 4]| r[0] * v.x + r[1] * v.y + r[2] * v.z + r[3];
        Vec3::new(row(&rows[0]), row(&rows[1]), row(&rows[2]))
    };
    let mut out = Vec::new();
    for part in document.meshes.iter().flat_map(|mesh| &mesh.primitives) {
        for ((at, slots), weights) in (part.positions.iter().zip(&part.joints)).zip(&part.weights) {
            let at = Vec3::from_array(*at);
            let moved = slots
                .iter()
                .zip(weights)
                .fold(Vec3::ZERO, |sum, (slot, weight)| {
                    sum + apply(&joints[usize::from(*slot)], at) * *weight
                });
            out.push(apply(&shown.place, moved));
        }
    }
    assert!(!out.is_empty());
    out
}

/// The least and the most of all corners.
pub fn around(all: &[Vec3]) -> (Vec3, Vec3) {
    all.iter().fold((all[0], all[0]), |(low, high), at| {
        (low.min(*at), high.max(*at))
    })
}

fn person(number: u32, name: &str, at: &str, rest: &str) -> String {
    format!("entity {number} \"{name}\"\n  position {at}\n{GUY}  script falls\n{rest}")
}

#[test]
fn somebody_who_is_shot_falls_and_lies_still_on_the_ground() {
    let body = format!("{FLOOR}{}", person(1, "Guy", "0 0.9 0", ""));
    let run = || {
        let (_folder, mut game) = game("shot", &[], &body);
        wait(&mut game, 30);
        let guy = id(&game, "Guy");
        let (low, high) = around(&corners(&game, guy));
        assert!(
            low.y.abs() < 0.1 && high.y > 1.5,
            "it stands: {low:?} {high:?}"
        );
        let before = corners(&game, guy);
        tell(&mut game, "Guy", "shot");
        step(&mut game);
        assert!(game.world().is_limp(guy));
        // It goes on from where it was.
        for (a, b) in before.iter().zip(corners(&game, guy)) {
            assert!((*a - b).length() < 0.15, "{a:?} {b:?}");
        }
        let mut deepest = 0.0_f32;
        for _ in 0..240 {
            step(&mut game);
            deepest = deepest.min(around(&corners(&game, guy)).0.y);
        }
        assert!(deepest > -0.12, "it is {deepest} m in the ground");
        let (low, high) = around(&corners(&game, guy));
        assert!(high.y < 0.75, "it lies: {low:?} {high:?}");
        assert!(
            low.z > -1.0 && high.z > 0.9,
            "it fell back: {low:?} {high:?}"
        );
        let resting = corners(&game, guy);
        wait(&mut game, 60);
        for (a, b) in resting.iter().zip(corners(&game, guy)) {
            assert!((*a - b).length() < 0.003, "it still moves: {a:?} {b:?}");
        }

        // The entity is on the ground where the figure is, and what looks for it finds it there.
        let at = position(&game, "Guy");
        assert!((at.y - 0.9).abs() < 0.03, "{at:?}");
        let middle = (low + high) * 0.5;
        assert!(
            (at.x - middle.x).abs() < 0.6 && (at.z - middle.z).abs() < 0.6,
            "{at:?}"
        );
        let look = |x: f32, z: f32| {
            let hit = game.world().raycast(Ray {
                origin: Vec3::new(x, 5.0, z),
                direction: Vec3::Y * -1.0,
                max_distance: 10.0,
                ignore: None,
            });
            hit.unwrap().entity
        };
        assert_eq!((look(at.x, at.z), look(at.x + 3.0, at.z)), (guy, 100));
        game.checksum()
    };
    assert_eq!(run(), run());
}

#[test]
fn who_gets_up_stands_where_they_lay_and_looks_the_right_way() {
    let body = format!(
        "{FLOOR}{}{}",
        person(1, "Back", "0 0.9 0", ""),
        person(2, "Front", "6 0.9 0", "")
    );
    let (_folder, mut game) = game("up", &[], &body);
    wait(&mut game, 30);
    // Both face -z: one is pushed over backwards, the other onto the face.
    tell(&mut game, "Back", "shot");
    tell(&mut game, "Front", "kicked");
    wait(&mut game, 240);
    said(&mut game);
    for (name, lay) in [("Back", "back"), ("Front", "front")] {
        let guy = id(&game, name);
        let lying = corners(&game, guy);
        let there = position(&game, name);
        tell(&mut game, name, "up");
        step(&mut game);
        assert_eq!(said(&mut game), [format!("{lay} false")]);
        // It begins as it lay, although the entity has turned.
        for (a, b) in lying.iter().zip(corners(&game, guy)) {
            assert!((*a - b).length() < 0.12, "{a:?} {b:?}");
        }
        wait(&mut game, 60);
        let (low, high) = around(&corners(&game, guy));
        assert!(
            low.y.abs() < 0.1 && high.y > 1.5,
            "it stands: {low:?} {high:?}"
        );
        let at = position(&game, name);
        assert!(
            (at - there).length() < 0.05 && (at.y - 0.9).abs() < 0.02,
            "{at:?}"
        );
        // Somebody on their back sits up facing the way they came from.
        let turn = game.world().transform(guy).unwrap().rotation;
        let faces = turn.rotate_vec(Vec3::Z * -1.0);
        assert!(
            faces.z < -0.7 && faces.y.abs() < 1e-3,
            "{name} looks {faces:?}"
        );
    }
}

#[test]
fn nobody_stands_up_under_a_low_ceiling() {
    let ceiling = "entity 5 \"Ceiling\"\n  position 0 1.4 0\n  collider box 12 0.2 12 static\n";
    let body = format!("{FLOOR}{}{ceiling}", person(1, "Guy", "0 0.9 9", ""));
    let (_folder, mut game) = game("ceiling", &[], &body);
    let guy = id(&game, "Guy");
    tell(&mut game, "Guy", "drop");
    wait(&mut game, 120);
    let there = game.world().transform(guy).unwrap();
    game.world_mut()
        .set_transform(
            guy,
            foundation::transform::Transform {
                translation: Vec3::new(0.0, 0.9, 0.0),
                ..there
            },
        )
        .unwrap();
    wait(&mut game, 30);
    said(&mut game);
    tell(&mut game, "Guy", "up");
    step(&mut game);
    assert_eq!(said(&mut game), ["nil true"]);
    let at = position(&game, "Guy");
    assert!(at.x.abs() < 0.3 && at.z.abs() < 0.3, "{at:?}");
}

#[test]
fn an_explosion_throws_a_body_and_nobody_steers_it() {
    let steers = "function fixed_update() entity.velocity = vector.create(-5, 0, 0) end";
    let body = format!(
        "{FLOOR}entity 2 \"Mover\"\n  script steers\n{}{}",
        person(1, "Guy", "0 0.9 0", ""),
        "entity 3 \"Wall\"\n  position 5 2 0\n  collider box 0.3 4 20 static\n"
    );
    let steers = steers.replace("entity.velocity", "world.find('Guy').velocity");
    let (_folder, mut game) = game("boom", &[("steers", &steers)], &body);
    tell(&mut game, "Guy", "drop");
    wait(&mut game, 90);
    let lay = position(&game, "Guy");
    assert!(lay.x.abs() < 1.5, "{lay:?}");
    tell(&mut game, "Guy", "boom");
    let mut furthest = 0.0_f32;
    for _ in 0..180 {
        step(&mut game);
        furthest = furthest.max(around(&corners(&game, 1)).1.x);
    }
    let at = position(&game, "Guy");
    assert!(at.x > lay.x + 1.0, "{lay:?} {at:?}");
    assert!(furthest < 5.0, "the wall stops it: {furthest}");
}

#[test]
fn a_level_begins_with_a_body_and_says_what_cannot_fall() {
    let body = format!(
        "{FLOOR}{}{}",
        person(1, "Guy", "0 0.9 0", "  ragdoll mass 90 limp\n"),
        person(2, "Other", "4 0.9 0", "  ragdoll mass 90\n")
    );
    let (folder, mut game) = game("start", &[], &body);
    wait(&mut game, 200);
    let height = |game: &Game, id| around(&corners(game, id)).1.y;
    assert!(height(&game, 1) < 0.75 && height(&game, 2) > 1.5);

    let falls = "function start() entity:go_limp() end";
    for (part, why) in [
        ("  collider box 1 1 1 dynamic 3\n", "it has no model"),
        ("  model cube\n", "model `cube`: nothing in it can move"),
    ] {
        let body = format!("{FLOOR}entity 1 \"Thing\"\n{part}  script now\n");
        let level = write(&folder, &[("now", falls)], &body);
        let mut game = start(&level);
        game.frame(0.02).unwrap();
        let fault = game.take_faults().remove(0).to_string();
        let expected = format!("`Thing` cannot go limp: {why}");
        assert!(fault.contains(&expected), "{fault}");
    }
    let both = person(
        1,
        "Guy",
        "0 0.9 0",
        "  ragdoll limp\n  breakable chunks 4\n",
    );
    let level = write(&folder, &[], &format!("{FLOOR}{both}"));
    let error = Project::open(&level)
        .and_then(|project| Game::new(project, GameOptions::default()))
        .err()
        .unwrap();
    assert!(
        error.contains("can only be one of the two") || error.contains("breakable"),
        "{error}"
    );
}

#[test]
fn bodies_lie_as_they_were_left_when_they_sleep_and_in_the_saved_game() {
    let folder = Folder::new("limp-saved");
    let body = plates(
        "parts 16 reach 48\n  remember",
        &format!(
            "{}{}",
            person(11, "Guy", "24 0.9 13", ""),
            person(12, "Corpse", "24 0.9 3", "  ragdoll limp\n")
        ),
    );
    let level = write(&folder, &[("walker", WALKER)], &body);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        step(&mut game);
        game
    };
    let mut game = play();
    tell(&mut game, "Guy", "shot");
    wait(&mut game, 300);
    tell(&mut game, "Corpse", "up");
    wait(&mut game, 60);
    let look = |game: &Game| corners(game, id(game, "Guy"));
    let same = |a: &[Vec3], b: &[Vec3]| {
        for (a, b) in a.iter().zip(b) {
            assert!((*a - *b).length() < 0.02, "{a:?} {b:?}");
        }
    };
    let lying = look(&game);
    let (corpse, guy) = (position(&game, "Corpse"), position(&game, "Guy"));
    walk(&mut game, 400.0);
    assert_eq!(game.world().find_by_name("Guy"), None);
    walk(&mut game, -390.0);
    same(&look(&game), &lying);
    game.save().unwrap();
    drop(game);

    let mut game = play();
    same(&look(&game), &lying);
    wait(&mut game, 60);
    same(&look(&game), &lying);
    let is_limp = |name: &str| game.world().is_limp(id(&game, name));
    assert!(is_limp("Guy") && !is_limp("Corpse"));
    assert!((position(&game, "Corpse") - corpse).length() < 0.02);
    assert!((position(&game, "Guy") - guy).length() < 0.02);
}

#[test]
fn a_heap_of_bodies_comes_to_rest_until_one_of_them_is_hit() {
    let place = |n: u32| (n % 3, n / 3);
    let guys = (0..9).map(|n| {
        let (x, z) = place(n);
        let at = format!("{} 0.9 {}", x as f32 * 0.85, z as f32 * 0.85);
        person(n + 1, &format!("Guy {n}"), &at, "")
    });
    let body = format!("{FLOOR}{}", guys.collect::<String>());
    let (_folder, mut game) = game("heap", &[], &body);
    wait(&mut game, 30);
    for n in 0..9 {
        let what = if n % 2 == 0 { "shot" } else { "kicked" };
        tell(&mut game, &format!("Guy {n}"), what);
    }
    wait(&mut game, 900);
    let lie = |game: &Game| (1..=9).map(|n| corners(game, n)).collect::<Vec<_>>();
    let before = lie(&game);
    wait(&mut game, 60);
    // What sleeps does not even tremble.
    assert!(lie(&game) == before, "they still move");
    tell(&mut game, "Guy 4", "shot");
    wait(&mut game, 20);
    let moved = corners(&game, 5)
        .iter()
        .zip(&before[4])
        .any(|(a, b)| (*a - *b).length() > 0.05);
    assert!(moved, "a blow wakes them");
}
