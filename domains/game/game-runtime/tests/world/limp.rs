//! Figures that lose their strength, fall, lie about and get up again, in whole games.

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Model, Project, Saves};
use game_script::{CarryHost as _, EntityId, GameHost as _, LimpHost as _, Ray};

use crate::parts::{WALKER, plates, walk};
use crate::support::{Folder, cube, key_and_door, position, start, step, wait};

pub const FLOOR: &str =
    "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 200 1 200 static\n";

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
    elseif name == "up when free" then print(entity:get_up({ seconds = 0.4, when_free = true }))
    elseif name == "brace" then entity:go_limp({ stiff = 1 })
    elseif name == "tire" then entity:go_limp({ stiff = 1, soften = 1 })
    elseif name == "walk" then entity:play_animation("walk", { loop = true })
    elseif name == "struggle" then entity:go_limp({ stiff = 0.6 })
    elseif name == "hit" then
        entity:flinch({ push = vector.create(0, 0, 60), at = entity.position + vector.create(0, 0.45, -0.1) })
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

/// The farthest that a corner of a figure is from where it was.
pub fn farthest(before: &[Vec3], now: &[Vec3]) -> f32 {
    let pairs = before.iter().zip(now);
    pairs.map(|(a, b)| (*a - *b).length()).fold(0.0, f32::max)
}

/// About how far the corners of a figure are apart at most.
fn length(all: &[Vec3]) -> f32 {
    let (first, last) = all.iter().fold((all[0], all[0]), |(a, b), at| {
        let farther = |from: Vec3, old: Vec3| (*at - from).length() > (old - from).length();
        if farther(a, b) {
            (a, *at)
        } else if farther(b, a) {
            (*at, b)
        } else {
            (a, b)
        }
    });
    (first - last).length()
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

const CEILING: &str = "entity 5 \"Ceiling\"\n  position 0 1.4 0\n  collider box 12 0.2 12 static\n";

/// Lets somebody fall and puts them where they have no room to stand.
fn lie_under_the_ceiling(game: &mut Game) {
    let guy = id(game, "Guy");
    tell(game, "Guy", "drop");
    wait(game, 120);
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
    wait(game, 30);
    said(game);
}

#[test]
fn nobody_stands_up_under_a_low_ceiling() {
    let body = format!("{FLOOR}{}{CEILING}", person(1, "Guy", "0 0.9 9", ""));
    let (_folder, mut game) = game("ceiling", &[], &body);
    lie_under_the_ceiling(&mut game);
    tell(&mut game, "Guy", "up");
    step(&mut game);
    assert_eq!(said(&mut game), ["nil true"]);
    let at = position(&game, "Guy");
    assert!(at.x.abs() < 0.3 && at.z.abs() < 0.3, "{at:?}");
}

#[test]
fn who_waits_for_room_gets_up_when_there_is_some() {
    let folder = Folder::new("limp-room");
    let guy = person(1, "Guy", "0 0.9 9", "");
    let body = format!("world\n  gravity 0 -9.81 0\n  remember\n{FLOOR}{guy}{CEILING}");
    let level = write(&folder, &[], &body);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        Game::new(Project::open(&level).unwrap(), options).unwrap()
    };
    let is_limp = |game: &Game| game.world().is_limp(1);
    let mut game = play();
    lie_under_the_ceiling(&mut game);
    // Who falls again waits no longer.
    tell(&mut game, "Guy", "up when free");
    wait(&mut game, 2);
    assert_eq!(said(&mut game), ["nil"]);
    tell(&mut game, "Guy", "drop");
    wait(&mut game, 2);
    game.world_mut().destroy(5);
    wait(&mut game, 60);
    assert!(is_limp(&game));
    drop(game);

    let mut game = play();
    lie_under_the_ceiling(&mut game);
    tell(&mut game, "Guy", "up when free");
    wait(&mut game, 60);
    assert!(is_limp(&game));
    game.save().unwrap();
    drop(game);
    let mut game = play();
    wait(&mut game, 60);
    assert!(is_limp(&game));
    game.world_mut().destroy(5);
    wait(&mut game, 12);
    assert!(!is_limp(&game));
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
                + &person(13, "Firm", "20 0.9 8", "")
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
    tell(&mut game, "Firm", "shot");
    step(&mut game);
    tell(&mut game, "Firm", "brace");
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
    // Who was firm still is.
    let long = length(&corners(&game, id(&game, "Firm")));
    assert!(is_limp("Firm") && long > 1.6, "{long}");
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

#[test]
fn a_figure_with_strength_keeps_its_pose_until_that_is_gone() {
    let people = ["Loose", "Firm", "Tired"].into_iter().zip(1..);
    let people = people.map(|(name, n)| person(n, name, &format!("{} 0.9 0", n * 3), ""));
    let body = format!("{FLOOR}{}", people.collect::<String>());
    let (_folder, mut game) = game("firm", &[], &body);
    wait(&mut game, 30);
    for (name, how) in [("Loose", "drop"), ("Firm", "brace"), ("Tired", "tire")] {
        tell(&mut game, name, how);
    }
    let high = |game: &Game, n| around(&corners(game, n)).1.y;
    wait(&mut game, 40);
    let [loose, firm, tired] = [1, 2, 3].map(|n| high(&game, n));
    assert!(loose < 1.45, "it falls down where it stands: {loose}");
    assert!(firm > 1.6 && tired > loose + 0.1, "{firm} {tired}");
    wait(&mut game, 300);
    let [loose, _, tired] = [1, 2, 3].map(|n| high(&game, n));
    assert!(loose < 0.8 && tired < 0.8, "{loose} {tired}");
    // What has none left sleeps like the others.
    let lying = corners(&game, 3);
    wait(&mut game, 60);
    assert!(farthest(&lying, &corners(&game, 3)) < 0.003);

    // It falls like a tree, with its head as far from its feet as before.
    let long = |game: &Game| length(&corners(game, 2));
    let before = long(&game);
    tell(&mut game, "Firm", "shot");
    let mut shortest = before;
    for _ in 0..180 {
        step(&mut game);
        shortest = shortest.min(long(&game));
    }
    assert!(high(&game, 2) < 0.9, "it lies: {}", high(&game, 2));
    assert!(shortest > 0.88 * before, "{before} {shortest}");
}

#[test]
fn whoever_struggles_follows_what_is_played() {
    let body = format!(
        "{FLOOR}{}{}",
        person(1, "Weak", "0 0.9 0", ""),
        person(2, "Lively", "6 0.9 0", "")
    );
    let (_folder, mut game) = game("struggle", &[], &body);
    wait(&mut game, 30);
    tell(&mut game, "Weak", "shot");
    tell(&mut game, "Lively", "shot");
    step(&mut game);
    tell(&mut game, "Lively", "struggle");
    for name in ["Weak", "Lively"] {
        tell(&mut game, name, "walk");
    }
    wait(&mut game, 240);
    // Both lie there. One of them walks on, on its back.
    let mut most = [0.0_f32; 2];
    let before = [1, 2].map(|n| corners(&game, n));
    for _ in 0..90 {
        step(&mut game);
        for n in [1, 2] {
            let now = corners(&game, n);
            assert!(around(&now).1.y < 1.1);
            let index = n as usize - 1;
            most[index] = most[index].max(farthest(&before[index], &now));
        }
    }
    assert!(most[0] < 0.01 && most[1] > 0.15, "{most:?}");
    tell(&mut game, "Lively", "drop");
    wait(&mut game, 30);
    let at = position(&game, "Lively");
    assert!((at.y - 0.9).abs() < 0.1, "{at:?}");
}

/// Bodies of a worker from the example game, which has elbows, and the script `catches`.
const WORKER: &str =
    "  collider capsule 0.35 1.8 character 80 friction 0 bounce 0\n  script catches\n";

/// The model `worker`, with its pictures.
pub fn worker_model(folder: &Folder) -> Vec<(String, String)> {
    let foundry = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/foundry");
    let mut assets = vec![("worker".to_owned(), "models/worker_1.glb".to_owned())];
    for cloth in ["metal", "iron"] {
        assets.extend(["color", "rough", "normal"].map(|kind| {
            let name = format!("{cloth}_{kind}");
            let file = format!("textures/{name}.jpg");
            (name, file)
        }));
    }
    for (_, file) in &assets {
        folder.write(file, &std::fs::read(foundry.join(file)).unwrap());
    }
    assets
}

/// A level with workers whose script is `catches`.
pub fn workers(name: &str, script: &str, body: &str) -> (Folder, Game) {
    let folder = Folder::new(name);
    let mut assets = worker_model(&folder);
    folder.write("catches.luau", script.as_bytes());
    assets.push(("catches".to_owned(), "catches.luau".to_owned()));
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (&**n, &**p)).collect();
    let game = start(&folder.level("catch", &assets, body));
    (folder, game)
}

/// Worker N, and their figure as entity 200 + N.
pub fn worker(n: u64, at: &str, rest: &str) -> String {
    format!(
        "entity {n} \"Worker {n}\"\n  position {at}\n{WORKER}{rest}\
         entity {} \"Figure {n}\"\n  parent {n}\n  position 0 -0.9 0\n  model worker animation \"idle\"\n",
        n + 200,
    )
}

const CATCHES: &str = r#"
function on_event(name)
    local how = { stiff = 0.6, protect = entity:get("protects") }
    how.push = vector.create(math.sin(entity:get("way")), 0, math.cos(entity:get("way"))) * 130
    how.at = entity.position + vector.create(0, 0.45, 0)
    entity:go_limp(how)
end
"#;

#[test]
fn hands_go_ahead_of_somebody_who_falls_and_the_head_stays_behind() {
    let mut high = Vec::new();
    std::thread::scope(|all| {
        let starts = [0.0, 0.06, 0.12, 0.18].map(|start| all.spawn(move || fall_all_around(start)));
        for start in starts {
            high.extend(start.join().unwrap());
        }
    });
    // Whichever way they fall, a hand is on the ground while the head is still far from it. Of 96 falls
    // from 12 starts the head was above 0.7 m in 91 with Rapier and in 85 with our engine, on average at
    // 0.805 and 0.791 m, and always above 0.65. At the same time ours is the higher one, by 3 to 4 cm:
    // the body falls more slowly. But with Rapier the hands hang 1 to 2 cm lower under the head, and are
    // down a step earlier. No strength, stiffness or speed of the muscles gives that back: those that
    // seem to let the head hit the ground harder, or do so by chance.
    let far = high.iter().filter(|head| **head > 0.7).count();
    assert!(far * 8 >= high.len() * 7, "{far}: {high:?}");
    assert!(high.iter().all(|head| *head > 0.65), "{high:?}");
    let mean = high.iter().sum::<f32>() / high.len() as f32;
    assert!(mean > 0.78, "{mean}: {high:?}");
}

/// Lets eight fall all around from `start` on, from behind, and eight who do not protect themselves.
/// How high the heads of the first are when a hand is on the ground.
fn fall_all_around(start: f32) -> Vec<f32> {
    let ways: Vec<f32> = (0..8)
        .map(|n| n as f32 * std::f32::consts::FRAC_PI_4 + start)
        .collect();
    let mut body = FLOOR.to_owned();
    let mut number: u64 = 0;
    for way in &ways {
        for protects in [false, true] {
            number += 1;
            body += &format!(
                "entity {number} \"Worker {number}\"\n  position {} 0.9 0\n{WORKER}  property protects bool {protects}\n  property way number {way}\n\
                 entity {} \"Figure {number}\"\n  parent {number}\n  position 0 -0.9 0\n  model worker animation \"idle\"\n",
                number * 4,
                number + 200,
            );
        }
    }
    let (_folder, mut game) = workers(&format!("limp-catch-{start}"), CATCHES, &body);
    wait(&mut game, 20);
    for n in 1..=number {
        tell(&mut game, &format!("Worker {n}"), "fall");
    }
    let heads = |game: &Game| -> Vec<Vec3> {
        let head = |n| {
            game.world()
                .joint_place(n + 200, "head")
                .unwrap()
                .translation
        };
        (1..=number).map(head).collect()
    };
    let mut lowest = vec![9.0_f32; number as usize];
    let mut blow = vec![0.0_f32; number as usize];
    // The middle of a hand, seen from its wrist.
    let palm = Vec3::new(0.08, 0.0, 0.0);
    let hand = |game: &Game, n: u64| {
        let low = ["hand.l", "hand.r"].map(|name| {
            let wrist = game.world().joint_place(n + 200, name).unwrap();
            (wrist.translation + wrist.rotation.rotate_vec(palm)).y
        });
        low[0].min(low[1])
    };
    let mut before = [heads(&game), heads(&game)];
    let mut landed = vec![None; number as usize];
    let mut late = Vec::new();
    for i in 0..150 {
        step(&mut game);
        let now = heads(&game);
        for n in 0..number as usize {
            lowest[n] = lowest[n].min(now[n].y);
            // The ground stops what falls.
            let change = now[n] - before[1][n] * 2.0 + before[0][n];
            blow[n] = blow[n].max(change.y * 60.0);
            if landed[n].is_none() && hand(&game, n as u64 + 1) < 0.08 {
                landed[n] = Some((i, now[n].y));
            }
        }
        let [_, old] = before;
        before = [old, now];
        if i == 40 {
            late = lowest.clone();
        }
    }
    println!("{late:.2?}\n{blow:.2?}\n{landed:.2?}");
    // Every second one protects themselves.
    let high = landed.iter().skip(1).step_by(2);
    let high: Vec<f32> = high.map(|at| at.unwrap().1).collect();
    let mean = |of: &[f32], first| of.iter().skip(first).step_by(2).sum::<f32>() / 8.0;
    // The ground hits their heads about half as hard, and later.
    assert!(mean(&blow, 1) < 0.65 * mean(&blow, 0));
    assert!(mean(&late, 1) > mean(&late, 0) + 0.12);
    // Then they do not go on with it: they lie there and stir as little as the others, who also
    // play somebody who stands. Or by less than anybody sees: they stir by 3 to 4.5 mm in a second, where
    // it was 38 to 74 with Rapier.
    wait(&mut game, 200);
    let lie = heads(&game);
    wait(&mut game, 60);
    let now = heads(&game);
    // Whoever lies on the pack on their back has their head a bit higher.
    assert!(now.iter().all(|head| head.y < 0.6), "{now:?}");
    for n in 1..=number {
        let hips = game.world().joint_place(n + 200, "hips").unwrap();
        assert!(hips.translation.y < 0.3, "{hips:?}");
    }
    let stirs: Vec<f32> = (lie.iter().zip(&now))
        .map(|(was, now)| (*was - *now).length())
        .collect();
    let few = (1.3 * mean(&stirs, 0)).max(0.005);
    assert!(mean(&stirs, 1) < few, "{stirs:?}");
    high
}

#[test]
fn somebody_who_is_hit_staggers_and_stands_on() {
    let body = format!("{FLOOR}{}", person(1, "Guy", "0 0.9 0", ""));
    let (_folder, mut game) = game("hit", &[], &body);
    wait(&mut game, 30);
    // What it does without the blow.
    let mut calm = Vec::new();
    for _ in 0..200 {
        calm.push(corners(&game, 1));
        step(&mut game);
    }
    drop(game);
    let folder = Folder::new("limp-hit-2");
    let mut game = start(&write(&folder, &[], &body));
    wait(&mut game, 30);
    tell(&mut game, "Guy", "hit");
    let mut off = Vec::new();
    for calm in &calm {
        off.push(farthest(calm, &corners(&game, 1)));
        assert!(!game.world().is_limp(1));
        step(&mut game);
    }
    let most = off.iter().copied().fold(0.0, f32::max);
    assert!((0.06..0.6).contains(&most), "{most}");
    // It takes no leaps, and it is over.
    let leaps = off.windows(2).map(|two| (two[1] - two[0]).abs());
    assert!(leaps.fold(0.0, f32::max) < 0.06);
    assert!(off[199] < 1e-3, "{}", off[199]);
    let at = position(&game, "Guy");
    assert!((at - Vec3::new(0.0, 0.9, 0.0)).length() < 0.02, "{at:?}");
}

#[test]
fn a_shot_knows_which_limb_it_hits() {
    let shoots = r#"
        function on_event(name)
            local guy = world.find("Guy")
            local function shoot(x, y)
                local hit = guy:limb_at(vector.create(x, y, -5), vector.create(0, 0, 1), 20)
                if hit then
                    print(hit.limb, hit.distance > 4 and hit.distance < 6, hit.normal.z < 0)
                else
                    print("nothing")
                end
            end
            if name == "standing" then
                shoot(0, 1.68)
                shoot(0, 1.2)
                shoot(0.8, 1.2)
                print(pcall(function() guy:limb_at(vector.zero, vector.zero) end))
            else
                local hit = guy:limb_at(guy.position + vector.create(0, 3, 0), vector.create(0, -1, 0))
                print(hit ~= nil and hit.point.y > 0 and hit.point.y < 0.8)
            end
        end
    "#;
    let body = format!(
        "{FLOOR}{}entity 2 \"Shooter\"\n  script shoots\n{}",
        person(1, "Guy", "0 0.9 0", ""),
        // Nobody hides behind anything here.
        "entity 3 \"Glass\"\n  position 0 1 -2\n  collider box 3 3 0.1 static\n"
    );
    let (_folder, mut game) = game("limbs", &[("shoots", shoots)], &body);
    wait(&mut game, 30);
    said(&mut game);
    tell(&mut game, "Shooter", "standing");
    step(&mut game);
    let heard = said(&mut game);
    println!("{heard:?}");
    let head = heard[0].to_lowercase();
    assert!(
        head.contains("head") && head.ends_with("true true"),
        "{heard:?}"
    );
    assert!(heard[1].ends_with("true true") && heard[1] != heard[0]);
    assert_eq!(heard[2], "nothing");
    assert!(heard[3].starts_with("false"), "{heard:?}");
    tell(&mut game, "Guy", "shot");
    wait(&mut game, 200);
    said(&mut game);
    tell(&mut game, "Shooter", "lying");
    step(&mut game);
    assert_eq!(said(&mut game), ["true"]);
}

#[test]
fn wrong_blows_are_told_to_the_script() {
    let wrong = r#"
        function start()
            local guy = world.find("Guy")
            local up = vector.create(0, 1, 0)
            print(pcall(function() guy:go_limp({ stiff = 1.5 }) end))
            print(pcall(function() guy:go_limp({ soften = -1 }) end))
            print(pcall(function() guy:flinch({ at = up }) end))
            print(pcall(function() entity:flinch({ push = up }) end))
            print(guy.limp)
        end
    "#;
    let body = format!(
        "{FLOOR}{}entity 2 \"Wrong\"\n  script wrong\n",
        person(1, "Guy", "0 0.9 0", "")
    );
    let (_folder, mut game) = game("wrong", &[("wrong", wrong)], &body);
    wait(&mut game, 5);
    let heard = said(&mut game);
    for (line, part) in heard.iter().zip([
        "`stiff` goes from 0 to 1, not 1.5",
        "`soften` cannot be less than 0",
        "needs a `push`",
        "`Wrong` cannot flinch: it has no model",
    ]) {
        assert!(line.starts_with("false") && line.contains(part), "{line}");
    }
    assert_eq!(heard[4], "false");
}
