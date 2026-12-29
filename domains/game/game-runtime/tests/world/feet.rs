//! Figures that stand on steps and slopes.

use foundation::vec::Vec3;
use game_runtime::world::Game;

use crate::support::{Folder, glb, start, step, wait};

/// How high the ankles are over the soles.
const ANKLE: f32 = 0.08;

/// A figure with legs, whose place is between its soles: the left foot is at x = 0.1 and the right
/// one at -0.1. Its clip stands still.
fn figure() -> Vec<u8> {
    let numbers = [
        vec![0.0, 1.0],
        vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0_f32],
        vec![0.0, 0.0, 0.0, 0.1, 0.0, 0.0, 0.0, 0.1, 0.0],
    ];
    let data: Vec<u8> = (numbers.concat().iter())
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let leg = |side: &str, x: f32, first: usize| {
        format!(
            r#"{{"name":"thigh_{side}","translation":[{x},-0.02,0],"children":[{}]}},
               {{"name":"shin_{side}","translation":[0,-0.42,0.06],"children":[{}]}},
               {{"name":"foot_{side}","translation":[0,-0.4,-0.09],"mesh":0}}"#,
            first + 1,
            first + 2
        )
    };
    let turns: Vec<String> = (0..7)
        .map(|node| format!(r#"{{"sampler":0,"target":{{"node":{node},"path":"rotation"}}}}"#))
        .collect();
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
        "buffers":[{{"byteLength":76}}],
        "bufferViews":[{{"buffer":0,"byteLength":8}},
            {{"buffer":0,"byteOffset":8,"byteLength":32}},
            {{"buffer":0,"byteOffset":40,"byteLength":36}}],
        "accessors":[{{"bufferView":0,"componentType":5126,"count":2,"type":"SCALAR"}},
            {{"bufferView":1,"componentType":5126,"count":2,"type":"VEC4"}},
            {{"bufferView":2,"componentType":5126,"count":3,"type":"VEC3"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":2}}}}]}}],
        "nodes":[{{"name":"hips","translation":[0,0.92,0],"children":[1,4]}},{},{}],
        "animations":[{{"name":"stand","samplers":[{{"input":0,"output":1}}],"channels":[{}]}}]}}"#,
        leg("l", 0.1, 1),
        leg("r", -0.1, 4),
        turns.join(",")
    );
    glb(&json, &data)
}

const GRAPH: &str = r#"{
  "format": "animation-graph", "version": 1,
  "clips": [{ "name": "stand" }],
  "machines": [{ "name": "body", "entry": "stand", "states": [{ "name": "stand", "clip": "stand" }] }],
  "layers": [{ "name": "base", "machine": "body" }],
  "feet": [{ "joint": "foot_l" }, { "joint": "foot_r", "reach": 0.3 }]
}"#;

fn game(name: &str, script: &str, body: &str) -> (Folder, Game) {
    let folder = Folder::new(name);
    folder.write("figure.glb", &figure());
    folder.write("stands.bsanim", GRAPH.as_bytes());
    folder.write("hero.luau", script.as_bytes());
    let assets = [
        ("figure", "figure.glb"),
        ("stands", "stands.bsanim"),
        ("hero", "hero.luau"),
    ];
    let game = start(&folder.level(name, &assets, body));
    (folder, game)
}

/// Where the left and the right ankle are drawn in the figure, and where the left toes point.
fn feet(game: &Game) -> ([Vec3; 2], Vec3) {
    let picture = game.picture();
    let joints = &picture.models[0].pose.as_ref().unwrap().joints;
    let ankle = |foot: usize| Vec3::from_array(joints[foot].map(|row| row[3]));
    let toes = Vec3::from_array(joints[0].map(|row| row[2]));
    ([ankle(0), ankle(1)], toes)
}

fn assert_heights(game: &Game, left: f32, right: f32) {
    let ([l, r], _) = feet(game);
    let near = |a: f32, b: f32| (a - b).abs() < 2e-3;
    assert!(
        near(l.y, left + ANKLE) && near(r.y, right + ANKLE),
        "{l:?} {r:?}, not {left} and {right}"
    );
}

const FLOOR: &str = "entity 10 \"Floor\"\n  position 0 -0.5 0\n  collider box 20 1 20 static\n";

#[test]
fn feet_find_steps_and_let_go_in_the_air() {
    let script = r#"
        local steps = 0
        function fixed_update()
            steps += 1
            if steps == 60 then entity.position = vector.create(0, 1, 0) end
            if steps == 120 then entity.position = vector.create(1.7, 0.15, 0) end
        end"#;
    // The step is 0.15 m high and begins between the feet.
    let body = format!(
        "{FLOOR}entity 1 \"Hero\"\n  model figure graph stands\n  script hero\n\
         entity 2 \"Step\"\n  position 0.85 0.05 0\n  collider box 1.7 0.2 2 static\n"
    );
    let (_folder, mut game) = game("feet-steps", script, &body);
    step(&mut game);
    let ([left, _], _) = feet(&game);
    assert!(left.y < ANKLE + 0.05, "it does not jump there: {left:?}");
    wait(&mut game, 55);
    assert_heights(&game, 0.15, 0.0);
    wait(&mut game, 60);
    assert_heights(&game, 0.0, 0.0);
    // On the other edge the right foot is on the step, and the left one hangs over it.
    wait(&mut game, 60);
    assert_heights(&game, -0.15, 0.0);
}

/// The feet stay on the ground then, which hides what is wrong.
#[test]
fn a_cutscene_that_leads_somebody_below_the_ground_says_so() {
    let play = "function start() entity:play_sequence() end";
    // Along a floor whose top is at 0, at three heights, and once so deep only for a moment.
    for (name, height, warns) in [
        ("feet-path-on", "0", false),
        ("feet-path-low", "-0.05", false),
        (
            "feet-path-short",
            "[[0, 0, \"linear\"], [1, 0], [1.2, -0.25], [1.4, 0]]",
            false,
        ),
        (
            "feet-path-below",
            "[[0, 0, \"linear\"], [1, 0], [2, -0.25]]",
            true,
        ),
        ("feet-path-deep", "-0.6", true),
    ] {
        let folder = Folder::new(name);
        folder.write("figure.glb", &figure());
        folder.write("stands.bsanim", GRAPH.as_bytes());
        folder.write("play.luau", play.as_bytes());
        let scene = format!(
            r#"{{"format": "sequence", "version": 1, "length": 4, "ends": "stay", "roles": [{{ "name": "Guest",
                "position": [[[0, 0, "linear"], [4, 4]], {height}, 0] }}]}}"#
        );
        folder.write("walk.bsseq", scene.as_bytes());
        let assets = [
            ("figure", "figure.glb"),
            ("stands", "stands.bsanim"),
            ("play", "play.luau"),
            ("walk", "walk.bsseq"),
        ];
        let body = format!(
            "{FLOOR}entity 1 \"Scene\"\n  script play\n  sequence walk\n  role \"Guest\" 2\n\
             entity 2 \"Guest\"\n  model figure graph stands\n"
        );
        let mut game = start(&folder.level(name, &assets, &body));
        wait(&mut game, 200);
        let log = game.world_mut().take_log();
        let log: Vec<&String> = log.iter().map(|(_, line)| line).collect();
        assert_eq!(log.len(), usize::from(warns), "{name}: {log:?}");
        if warns {
            assert!(
                log[0].contains("role `Guest`") && log[0].contains("bent knees"),
                "{log:?}"
            );
        }
    }
}

#[test]
fn feet_lie_on_a_slope_whichever_way_the_figure_looks() {
    // The slope goes up by a quarter of its length along x. The hero looks along x.
    let half = (0.25_f32).atan() * 0.5;
    let turn = std::f32::consts::FRAC_1_SQRT_2;
    let body = format!(
        "entity 1 \"Hero\"\n  rotation 0 {turn} 0 {turn}\n  model figure graph stands\n\
         entity 2 \"Slope\"\n  position {} {} 0\n  rotation 0 0 {} {}\n  collider box 20 1 20 static\n",
        0.5 * (2.0 * half).sin(),
        -0.5 * (2.0 * half).cos(),
        half.sin(),
        half.cos()
    );
    let (_folder, mut game) = game("feet-slope", "", &body);
    wait(&mut game, 60);
    let ([left, right], toes) = feet(&game);
    // Ankles are 0.03 m behind the middle, so the ground there is that much lower.
    assert!((left.y - right.y).abs() < 1e-3, "{left:?} {right:?}");
    assert!((left.y - ANKLE + 0.0075).abs() < 2e-3, "{left:?}");
    let up = toes.y / toes.z;
    assert!((up - 0.25).abs() < 0.01, "{toes:?}");
}

#[test]
fn a_figure_on_a_character_stands_where_its_capsule_ends() {
    let body = format!(
        "{FLOOR}entity 1 \"Hero\"\n  position 0 1.2 0\n  collider capsule 0.3 1.8 character 70\n\
         entity 2 \"Body\"\n  parent 1\n  position 0 -0.9 0\n  model figure graph stands\n"
    );
    let (_folder, mut game) = game("feet-character", "", &body);
    wait(&mut game, 120);
    let hero = crate::support::position(&game, "Hero").y;
    let ([left, right], _) = feet(&game);
    for foot in [left, right] {
        let over = hero - 0.9 + foot.y;
        assert!((over - ANKLE).abs() < 1e-3, "{over} over the floor");
    }
}
