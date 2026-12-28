//! What floats, what sinks and who swims.

use foundation::vec::Vec3;
use game_runtime::world::Game;
use game_script::{EntityId, GameHost as _, NavHost as _, ScriptValue, WaterHost as _};

use crate::paths;
use crate::support::{Folder, position, start, step, stick, wait};

/// Writes down what its script hears of water.
const LISTENER: &str = r#"
function on_event(name, data)
    if name == "water_enter" or name == "water_exit" then
        local other = data.water or data.other
        local line = name .. " " .. (other.valid and other.name or "gone")
        entity:set("heard", (entity:get("heard") or "") .. line .. ";")
        if data.speed and not entity:get("speed") then entity:set("speed", data.speed) end
    end
end
"#;

/// A pool of 60 by 60 metres, 10 deep, with `kind` of water up to y = 0.
fn pool(folder: &Folder, kind: &str, scripts: &[(&str, &str)], body: &str) -> Game {
    let mut assets = Vec::new();
    for (name, text) in scripts.iter().chain(&[("listener", LISTENER)]) {
        folder.write(&format!("{name}.luau"), text.as_bytes());
        assets.push((*name, format!("{name}.luau")));
    }
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (*n, p.as_str())).collect();
    let text = format!(
        "entity 90 \"Pool\"\n  position 0 0 0\n  water {kind}\n  script listener\n\
         entity 91 \"Ground\"\n  position 0 -10.5 0\n  collider box 80 1 80 static\n{body}"
    );
    start(&folder.level("pool", &assets, &text))
}

fn crate_of(id: u32, name: &str, at: [f32; 3], size: [f32; 3], mass: f32) -> String {
    let [x, y, z] = at;
    let [a, b, c] = size;
    format!(
        "entity {id} \"{name}\"\n  position {x} {y} {z}\n  collider box {a} {b} {c} dynamic {mass}\n  script listener\n"
    )
}

fn text(game: &Game, id: EntityId, key: &str) -> String {
    match game.world().property(id, key) {
        Some(ScriptValue::Text(text)) => text,
        None => String::new(),
        other => panic!("{other:?}"),
    }
}

fn share(game: &mut Game, id: EntityId) -> f32 {
    let now = game.world_mut().in_water(id);
    now.map_or(0.0, |now| now.share)
}

#[test]
fn light_things_float_and_heavy_ones_sink_and_scripts_hear_of_it() {
    let folder = Folder::new("water-float");
    let body = [
        crate_of(1, "Cork", [-8.0, 4.0, 0.0], [1.0; 3], 150.0),
        crate_of(2, "Anvil", [8.0, 4.0, 0.0], [1.0; 3], 3000.0),
        crate_of(3, "Dry", [35.0, -9.4, 0.0], [1.0; 3], 300.0),
    ];
    let mut game = pool(&folder, "lake 60 60 deep 11", &[], &body.concat());
    wait(&mut game, 30);
    assert_eq!(text(&game, 1, "heard"), "");
    wait(&mut game, 600);
    let cork = position(&game, "Cork").y;
    assert!((cork - 0.35).abs() < 0.02, "{cork}");
    assert!((share(&mut game, 1) - 0.15).abs() < 0.02);
    assert!((position(&game, "Anvil").y + 9.5).abs() < 0.02);
    assert_eq!(share(&mut game, 2), 1.0);
    assert_eq!(share(&mut game, 3), 0.0);
    // It is so light that it may jump out once more.
    let heard = text(&game, 1, "heard");
    assert!(heard.starts_with("water_enter Pool;") && heard.ends_with("water_enter Pool;"));
    assert_eq!(text(&game, 3, "heard"), "");
    let both = text(&game, 90, "heard");
    assert!(both.contains("water_enter Cork;") && both.contains("water_enter Anvil;"));
    // It fell 3.5 m.
    let Some(ScriptValue::Number(speed)) = game.world().property(1, "speed") else {
        panic!("no speed");
    };
    assert!((7.5..8.6).contains(&speed), "{speed}");
    // The physics has let it rest, or it would move a little, and it is still in the water.
    let lies = game.world().transform(1);
    for _ in 0..30 {
        step(&mut game);
        assert_eq!(game.world().velocity(1), Some(Vec3::ZERO));
        assert_eq!(game.world().transform(1), lies);
    }
    assert_eq!(text(&game, 1, "heard"), heard);
    // The water goes down, and everything with it.
    let down = paths::stands(Vec3::new(0.0, -5.0, 0.0));
    game.world_mut().set_transform(90, down).unwrap();
    wait(&mut game, 400);
    let cork = position(&game, "Cork").y;
    assert!((cork + 4.65).abs() < 0.03, "{cork}");
    game.world_mut().destroy(90);
    wait(&mut game, 200);
    assert!((position(&game, "Cork").y + 9.5).abs() < 0.03);
    assert!(text(&game, 1, "heard").ends_with("water_exit gone;"));
    assert_eq!(share(&mut game, 1), 0.0);
}

/// A long raft lies as the waves do, and a small buoy is as high as the surface a script sees.
#[test]
fn what_floats_goes_with_the_waves() {
    let folder = Folder::new("water-waves");
    let body = [
        crate_of(1, "Buoy", [-8.0, 0.0, 0.0], [0.4; 3], 20.0),
        crate_of(2, "Raft", [8.0, 0.0, 0.0], [4.0, 0.6, 6.0], 5000.0),
    ];
    let mut game = pool(&folder, "sea deep 30 waves 1 30", &[], &body.concat());
    wait(&mut game, 300);
    let (mut low, mut high) = (0.0_f32, 0.0_f32);
    let mut leans = 0.0_f32;
    for _ in 0..900 {
        step(&mut game);
        let at = position(&game, "Buoy");
        let height = game.world().water_at(at).unwrap().height;
        (low, high) = (low.min(height), high.max(height));
        assert!((at.y - height).abs() < 0.25, "{at:?} {height}");
        let raft = game.world().transform(2).unwrap();
        let top = game.world().water_at(raft.translation).unwrap();
        assert!((raft.translation.y - top.height).abs() < 0.35, "{raft:?}");
        let up = raft.rotation.rotate_vec(Vec3::Y);
        leans = leans.max(up.x.hypot(up.z));
    }
    assert!(high - low > 0.5, "{low} {high}");
    assert!((0.02..0.35).contains(&leans), "{leans}");
}

const SWIMMER: &str = r#"
function control()
    local up = entity.velocity.y
    if entity.swimming then up = entity:get("up") or up end
    entity.velocity = vector.create(input.value("move_x") * 4, up, 0)
    entity:set("swims", entity.swimming)
    entity:set("wet", entity.submerged)
end
"#;

#[test]
fn a_character_swims_dives_and_walks_ashore() {
    let folder = Folder::new("water-swim");
    let body = "entity 1 \"Hero\"\n  position 0 3 0\n  \
                collider capsule 0.4 1.8 character 70\n  script swimmer\n\
                entity 2 \"Shore\"\n  position 22 -4 0\n  rotation-degrees 0 0 20\n  \
                collider box 40 1 20 static\n";
    let mut game = pool(&folder, "lake 60 60 deep 11", &[("swimmer", SWIMMER)], body);
    let swims = |game: &Game| game.world().property(1, "swims") == Some(ScriptValue::Bool(true));
    wait(&mut game, 20);
    assert!(!swims(&game));
    wait(&mut game, 400);
    assert!(swims(&game));
    // Its head is out of the water.
    let rest = position(&game, "Hero").y;
    assert!((-0.8..-0.4).contains(&rest), "{rest}");
    game.world_mut()
        .set_property(1, "up", Some(ScriptValue::Number(-2.0)))
        .unwrap();
    wait(&mut game, 120);
    let deep = position(&game, "Hero").y;
    assert!((deep - (rest - 4.0)).abs() < 0.5, "{deep}");
    assert_eq!(
        game.world().property(1, "wet"),
        Some(ScriptValue::Number(1.0))
    );
    game.world_mut().set_property(1, "up", None).unwrap();
    // It comes up by itself, at half a metre per second.
    wait(&mut game, 700);
    let up = position(&game, "Hero").y;
    assert!((up - rest).abs() < 0.05, "{up} {rest}");
    // Slower than on land, and out over the shore.
    let before = position(&game, "Hero").x;
    stick(&mut game, 1.0, 0.0);
    wait(&mut game, 60);
    let went = position(&game, "Hero").x - before;
    assert!((2.0..3.2).contains(&went), "{went}");
    // The shore is 30 m away.
    for _ in 0..900 {
        if position(&game, "Hero").y > 1.0 {
            break;
        }
        step(&mut game);
    }
    let now = position(&game, "Hero");
    assert!(now.y > 1.0 && !swims(&game), "{now:?}");
    assert_eq!(share(&mut game, 1), 0.0);
}

/// The bed is dug into the hill, and the river takes along what floats in it.
#[test]
fn a_river_flows_in_its_bed() {
    let folder = Folder::new("water-river");
    let body = "entity 1 \"Brook\"\n  path width 8\n  point -45 5 0\n  point 0 5 0\n  point 45 4 0\n  \
                water river bed 6 deep 2 flow 2\nentity 2 \"Log\"\n  position -30 5.5 1\n  \
                collider box 1.5 0.5 0.5 dynamic 150\n";
    let mut game = start(&paths::level(&folder, &[], body));
    let ground = paths::below(&game, 0.0, 0.0);
    assert!((ground.1 - 3.0).abs() < 0.1, "{ground:?}");
    wait(&mut game, 120);
    let before = position(&game, "Log");
    wait(&mut game, 300);
    let now = position(&game, "Log");
    let went = now.x - before.x;
    assert!((6.0..10.5).contains(&went), "{before:?} {now:?}");
    let top = game.world().water_at(now).unwrap();
    assert!(top.flow.x > 1.0 && (now.y - top.height).abs() < 0.3);
    // Its bed holds it where it is.
    let to = paths::stands(Vec3::new(0.0, 1.0, 0.0));
    let error = game.world_mut().set_transform(1, to).unwrap_err();
    assert!(error.contains("cannot be moved"), "{error}");
}

#[test]
fn walkers_go_around_deep_water_and_wade_through_a_ford() {
    let folder = Folder::new("water-walk");
    let brook = |deep: f32| {
        format!(
            "entity 1 \"Pond\"\n  position 0 12 0\n  water lake 60 12 deep 0.5\n\
             entity 2 \"Plain\"\n  position 0 20 0\n  collider box 80 1 80 static\n\
             entity 3 \"Flood\"\n  position 0 {} 0\n  water lake 60 12 deep 5\n",
            20.5 + deep
        )
    };
    let across = |deep: f32| {
        let game = start(&paths::level(&folder, &[], &brook(deep)));
        let world = game.world();
        let ends = [15.0, -15.0].map(|z| Vec3::new(0.0, 20.5, z));
        let way = world.path(ends[0], ends[1], None).unwrap();
        assert!(way.complete);
        let points = way.points.iter();
        points.map(|p| p.x.abs()).fold(0.0, f32::max)
    };
    assert!(across(0.8) < 1.0);
    let around = across(1.5);
    assert!((29.5..32.0).contains(&around), "{around}");
}

/// The renderer makes waves from this.
#[test]
fn the_picture_has_all_that_moves_through_the_water() {
    let folder = Folder::new("water-stirs");
    let body = [
        crate_of(1, "Cork", [-8.0, 0.0, 0.0], [1.0; 3], 500.0),
        crate_of(2, "Dry", [35.0, -9.4, 0.0], [1.0; 3], 300.0),
        crate_of(3, "Falls", [8.0, 9.0, 0.0], [1.0, 1.0, 3.0], 900.0),
        "entity 4 \"Ferry\"\n  position 0 0.5 20\n  rotation-degrees 0 90 0\n  \
         collider box 4 3 12 kinematic\n\
         entity 5 \"Post\"\n  position 0 0 -20\n  collider box 1 4 1 static\n\
         entity 6 \"Hero\"\n  position 20 0 0\n  collider capsule 0.4 1.8 character 70\n"
            .to_owned(),
    ];
    let mut game = pool(&folder, "lake 60 60 deep 11", &[], &body.concat());
    wait(&mut game, 30);
    let of = |game: &Game, id| {
        let mut all = game.picture().stirs.into_iter();
        all.find(|stir| stir.id == id)
    };
    let mut ids: Vec<_> = game.picture().stirs.iter().map(|stir| stir.id).collect();
    ids.sort_unstable();
    // What does not move makes no waves, nor what is on dry ground, nor what is still high up.
    assert_eq!(ids, [1, 4, 6]);
    let ferry = of(&game, 4).unwrap();
    assert_eq!((ferry.at, ferry.tall), ([0.0, 20.0], 3.0));
    assert!((ferry.deep - 1.0).abs() < 1e-3, "{ferry:?}");
    // It lies across.
    assert!(ferry.right[0].abs() < 1e-3 && (ferry.half[0] - 2.0).abs() < 1e-3);
    assert!((ferry.half[1] - 6.0).abs() < 1e-3, "{ferry:?}");
    let hero = of(&game, 6).unwrap();
    assert!(
        (hero.half[0] - 0.4).abs() < 1e-3 && hero.deep > 1.0,
        "{hero:?}"
    );

    // It is there before it hits the water, and goes into it from picture to picture.
    let mut deep = Vec::new();
    for _ in 0..120 {
        wait(&mut game, 1);
        deep.extend(of(&game, 3).map(|stir| stir.deep));
    }
    assert!((-2.0..-0.5).contains(&deep[0]), "{deep:?}");
    assert!(
        deep.windows(2).all(|two| (two[1] - two[0]).abs() < 0.3),
        "{deep:?}"
    );
    assert!(deep.iter().any(|deep| *deep > 0.8), "{deep:?}");
}
