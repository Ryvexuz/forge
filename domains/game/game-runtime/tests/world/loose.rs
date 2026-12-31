//! Capes that swing on figures, in whole games.

use foundation::vec::Vec3;
use game_runtime::world::Game;
use game_script::LimpHost as _;

use crate::limp::tell;
use crate::support::{Folder, glb, start, step, wait};

/// The joints of the figure: name, the one above, where it is next to that, and the box around it.
type Part = (&'static str, Option<usize>, [f32; 3], [[f32; 3]; 2]);

const LEG: [[f32; 3]; 2] = [[-0.08, -0.86, -0.08], [0.08, 0.06, 0.08]];
const PANEL: [[f32; 3]; 2] = [[-0.22, -0.22, -0.01], [0.22, 0.0, 0.01]];
/// Somebody 1.75 m high who looks along -z, with a cape of five parts on the back.
const PARTS: [Part; 10] = [
    (
        "hips",
        None,
        [0.0, 0.95, 0.0],
        [[-0.2, -0.1, -0.11], [0.2, 0.15, 0.11]],
    ),
    (
        "chest",
        Some(0),
        [0.0, 0.15, 0.0],
        [[-0.2, 0.0, -0.12], [0.2, 0.4, 0.12]],
    ),
    (
        "head",
        Some(1),
        [0.0, 0.42, 0.0],
        [[-0.1, 0.0, -0.1], [0.1, 0.24, 0.1]],
    ),
    ("leg.l", Some(0), [-0.11, -0.08, 0.0], LEG),
    ("leg.r", Some(0), [0.11, -0.08, 0.0], LEG),
    ("cape.1", Some(1), [0.0, 0.38, 0.15], PANEL),
    ("cape.2", Some(5), [0.0, -0.22, 0.0], PANEL),
    ("cape.3", Some(6), [0.0, -0.22, 0.0], PANEL),
    ("cape.4", Some(7), [0.0, -0.22, 0.0], PANEL),
    ("cape.5", Some(8), [0.0, -0.22, 0.0], PANEL),
];
const LEGS: [usize; 2] = [3, 4];
const CAPE: std::ops::Range<usize> = 5..10;

/// Where a joint is in the figure at rest.
fn at_rest(joint: usize) -> Vec3 {
    let (_, above, at, _) = PARTS[joint];
    above.map_or(Vec3::ZERO, at_rest) + Vec3::from_array(at)
}

/// The clip `run` swings the legs by 35 degrees to the front and to the back, 1.7 times a second.
fn figure() -> Vec<u8> {
    let turns = |angles: [f32; 5]| {
        let turn = |angle: f32| [(angle * 0.5).sin(), 0.0, 0.0, (angle * 0.5).cos()];
        angles.map(turn).concat()
    };
    let (mut places, mut joints, mut weights) = (Vec::new(), Vec::new(), Vec::new());
    let mut corners = Vec::new();
    let mut binds = Vec::new();
    for (joint, (_, _, _, ends)) in PARTS.iter().enumerate() {
        let first = joint as u16 * 8;
        let at = at_rest(joint);
        for corner in 0..8 {
            let side = |axis: usize| ends[corner >> axis & 1][axis];
            places.extend((at + Vec3::new(side(0), side(1), side(2))).to_array());
            joints.extend([joint as u16, 0, 0, 0]);
            weights.extend([1.0_f32, 0.0, 0.0, 0.0]);
        }
        for [a, b, c, d] in [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ] {
            corners.extend([a, b, c, a, c, d].map(|corner: u16| first + corner));
        }
        let [x, y, z] = at.to_array();
        binds.extend([1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        binds.extend([-x, -y, -z, 1.0]);
    }
    let bytes = |numbers: &[f32]| numbers.iter().flat_map(|v| v.to_le_bytes()).collect();
    let shorts = |numbers: &[u16]| numbers.iter().flat_map(|v| v.to_le_bytes()).collect();
    let count = places.len() / 3;
    // Bytes, what they are, how many, and how many numbers each has.
    let lists: [(Vec<u8>, u32, usize, &str); 8] = [
        (bytes(&places), 5126, count, "VEC3"),
        (shorts(&joints), 5123, count, "VEC4"),
        (bytes(&weights), 5126, count, "VEC4"),
        (shorts(&corners), 5123, corners.len(), "SCALAR"),
        (bytes(&binds), 5126, PARTS.len(), "MAT4"),
        (bytes(&[0.0, 0.15, 0.3, 0.45, 0.6]), 5126, 5, "SCALAR"),
        (bytes(&turns([0.0, 0.61, 0.0, -0.61, 0.0])), 5126, 5, "VEC4"),
        (bytes(&turns([0.0, -0.61, 0.0, 0.61, 0.0])), 5126, 5, "VEC4"),
    ];
    let (mut data, mut views, mut accessors) = (Vec::new(), Vec::new(), Vec::new());
    for (view, (list, kind, count, shape)) in lists.iter().enumerate() {
        views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            data.len(),
            list.len()
        ));
        accessors.push(format!(
            r#"{{"bufferView":{view},"componentType":{kind},"count":{count},"type":"{shape}"}}"#
        ));
        data.extend(list);
    }
    let nodes = PARTS.iter().enumerate().map(|(joint, (name, _, at, _))| {
        let below = (0..PARTS.len()).filter(|other| PARTS[*other].1 == Some(joint));
        let below: Vec<usize> = below.collect();
        let below = match &below[..] {
            [] => String::new(),
            below => format!(r#","children":{below:?}"#),
        };
        format!(r#"{{"name":"{name}","translation":{at:?}{below}}}"#)
    });
    let nodes: Vec<String> = nodes.collect();
    let all: Vec<usize> = (0..PARTS.len()).collect();
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0,{body}]}}],
        "buffers":[{{"byteLength":{}}}],"bufferViews":[{}],"accessors":[{}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"JOINTS_0":1,"WEIGHTS_0":2}},
            "indices":3}}]}}],
        "skins":[{{"joints":{all:?},"inverseBindMatrices":4}}],
        "nodes":[{},{{"name":"body","mesh":0,"skin":0}}],
        "animations":[{{"name":"run",
            "samplers":[{{"input":5,"output":6}},{{"input":5,"output":7}}],
            "channels":[{{"sampler":0,"target":{{"node":3,"path":"rotation"}}}},
                {{"sampler":1,"target":{{"node":4,"path":"rotation"}}}}]}}]}}"#,
        data.len(),
        views.join(","),
        accessors.join(","),
        nodes.join(","),
        body = PARTS.len(),
    );
    glb(&json, &data)
}

const GRAPH: &str = r#"{
  "format": "animation-graph", "version": 1,
  "clips": [{ "name": "run" }],
  "machines": [{ "name": "body", "entry": "run", "states": [{ "name": "run", "clip": "run" }] }],
  "layers": [{ "name": "base", "machine": "body" }],
  "dangle": [{ "joint": "cape.1", "hertz": 0.3, "radius": 0.03 }]
}"#;

const RUNS: &str = r#"
local speed = 0
function on_event(name)
    if name == "run" then speed = 5
    elseif name == "stop" then speed = 0
    elseif name == "drop" then entity:go_limp()
    elseif name == "up" then entity:get_up(0.4)
    end
end
function fixed_update(dt)
    entity.position += vector.create(0, 0, -speed * dt)
end
"#;

const FLOOR: &str = "entity 10 \"Floor\"\n  position 0 -0.5 0\n  collider box 200 1 200 static\n";

fn game(name: &str, world: &str, graph: &str, body: &str) -> (Folder, Game) {
    let folder = Folder::new(name);
    folder.write("figure.glb", &figure());
    folder.write("runs.bsanim", graph.as_bytes());
    folder.write("hero.luau", RUNS.as_bytes());
    let assets = [
        ("figure", "figure.glb"),
        ("runs", "runs.bsanim"),
        ("hero", "hero.luau"),
    ];
    let body = format!("{world}{FLOOR}entity 1 \"Hero\"\n  model figure graph runs\n{body}");
    let game = start(&folder.level(name, &assets, &body));
    (folder, game)
}

/// Moves a point from the figure at rest to where a joint has it in the picture.
fn moved(game: &Game, joint: usize, at: Vec3) -> Vec3 {
    let picture = game.picture();
    let hero = picture.models.iter().find(|m| m.entity == 1).unwrap();
    let rows = &hero.pose.as_ref().unwrap().joints[joint];
    let row = |r: &[f32; 4]| r[0] * at.x + r[1] * at.y + r[2] * at.z + r[3];
    Vec3::new(row(&rows[0]), row(&rows[1]), row(&rows[2]))
}

/// The lower ends of the parts of the cape, in the space of the figure.
fn cape(game: &Game) -> Vec<Vec3> {
    let end = Vec3::new(0.0, -0.22, 0.0);
    let ends = CAPE.map(|joint| moved(game, joint, at_rest(joint) + end));
    ends.collect()
}

/// The same in the world.
fn cape_there(game: &Game) -> Vec<Vec3> {
    let picture = game.picture();
    let hero = picture.models.iter().find(|m| m.entity == 1).unwrap();
    let there = |at: Vec3| {
        let row = |r: &[f32; 4]| r[0] * at.x + r[1] * at.y + r[2] * at.z + r[3];
        Vec3::new(
            row(&hero.place[0]),
            row(&hero.place[1]),
            row(&hero.place[2]),
        )
    };
    cape(game).into_iter().map(there).collect()
}

/// How far a place is from the middle of a leg.
fn from_leg(game: &Game, leg: usize, at: Vec3) -> f32 {
    let [hip, sole] = [0.0, -0.86].map(|y| moved(game, leg, at_rest(leg) + Vec3::new(0.0, y, 0.0)));
    let along = sole - hip;
    let part = ((at - hip).dot(along) / along.dot(along)).clamp(0.0, 1.0);
    (at - (hip + along * part)).length()
}

#[test]
fn a_cape_flies_behind_somebody_who_runs_and_slides_off_the_legs() {
    let (_folder, mut game) = game("cape-run", "", GRAPH, "  script hero\n");
    // The feet kick the cape, which hangs straight down in the file.
    let mut kicked = 0.0_f32;
    let mut free = |game: &mut Game, steps: usize| {
        for i in 0..steps {
            step(game);
            for at in cape(game).into_iter().take(4) {
                for leg in LEGS {
                    let away = from_leg(game, leg, at);
                    assert!(
                        away > 0.085,
                        "it is {away} m from the leg in step {i}: {at:?}"
                    );
                }
                kicked = kicked.max(at.z);
            }
        }
        std::mem::take(&mut kicked)
    };
    let most = free(&mut game, 180);
    assert!((0.17..0.75).contains(&most), "{most}");
    tell(&mut game, "Hero", "run");
    free(&mut game, 90);
    let end = cape(&game)[4];
    assert!(end.z > 0.6, "it hangs at {end:?} while they run");
    // When they stop, it swings forward onto the back, and never through it.
    tell(&mut game, "Hero", "stop");
    free(&mut game, 240);
    let end = cape(&game)[4];
    assert!(end.z < 0.6 && end.y < 0.8, "it hangs at {end:?} again");
}

#[test]
fn a_cape_is_as_in_the_file_without_the_graph_and_blows_in_the_wind() {
    let without = GRAPH.replace(r#""dangle""#, r#""feet""#);
    let without = without.replace(r#"{ "joint": "cape.1", "hertz": 0.3, "radius": 0.03 }"#, "");
    let (_folder, mut still) = game("cape-still", "", &without, "");
    wait(&mut still, 60);
    for (joint, end) in CAPE.zip(cape(&still)) {
        let usual = at_rest(joint) - Vec3::Y * 0.22;
        assert!((end - usual).length() < 1e-5, "{end:?} {usual:?}");
    }
    // From the front, in gusts, on somebody who stands.
    let stands = GRAPH.replace(r#""clip": "run" }"#, r#""clip": "run", "speed": 0 }"#);
    let (_folder, mut windy) = game("cape-wind", "world\n  wind 0 0 6\n", &stands, "");
    wait(&mut windy, 240);
    let (mut least, mut most) = (f32::MAX, f32::MIN);
    for _ in 0..240 {
        step(&mut windy);
        let end = cape(&windy)[4];
        (least, most) = (least.min(end.z), most.max(end.z));
    }
    assert!(
        least > 0.15 && most < 1.2 && most - least > 0.05,
        "{least} to {most}"
    );
}

#[test]
fn a_cape_falls_and_gets_up_with_its_owner() {
    let mut leaps = Vec::new();
    std::thread::scope(|all| {
        let starts = [0, 2, 4, 6, 8, 10, 12, 14].map(|late| all.spawn(move || cape_falls(late)));
        for start in starts {
            leaps.push(start.join().unwrap());
        }
    });
    // How fast it is at most hangs on where it is when they fall. Over 40 starts, in metres in a step:
    //
    // |                      | Rapier     | ours       | either with 32 finer steps |
    // | falls: middle, most  | 0.40, 0.61 | 0.38, 0.59 | 0.41, 0.59 and 0.39, 0.55  |
    // | gets up: middle, most| 0.39, 0.43 | 0.41, 0.45 | 0.39, 0.46 and 0.38, 0.48  |
    // | lies to the side in  | 7 of 40    | 39         | 27 and 29                  |
    //
    // Whoever lies on it sideways swings it all the way round. One that is put somewhere is much faster.
    println!("{leaps:.3?}");
    let calm = leaps.iter().filter(|(down, _)| *down < 0.37).count();
    assert!(calm >= 3, "{leaps:?}");
    let mut ups: Vec<f32> = leaps.iter().map(|(_, up)| *up).collect();
    ups.sort_by(f32::total_cmp);
    assert!(ups[4] < 0.42, "{leaps:?}");
    assert!(
        leaps.iter().all(|(down, up)| *down < 0.52 && *up < 0.5),
        "{leaps:?}"
    );
}

/// Falls so many steps later. How far the cape leaps at most in a step, when they fall and get up.
fn cape_falls(late: usize) -> (f32, f32) {
    let rest = "  position 0 0.875 0\n  collider capsule 0.3 1.75 character 70\n  script hero\n";
    // The origin of a character is in its middle.
    let (_folder, mut game) = game(&format!("cape-limp-{late}"), "", GRAPH, rest);
    wait(&mut game, 60);
    let mut last = cape_there(&game);
    let mut most = 0.0_f32;
    let mut calm = |game: &mut Game, steps: usize| {
        for _ in 0..steps {
            step(game);
            let now = cape_there(game);
            let far = last.iter().zip(&now).map(|(a, b)| (*a - *b).length());
            most = far.fold(most, f32::max);
            last = now;
        }
        std::mem::take(&mut most)
    };
    // They run into it, with the cape in the air.
    tell(&mut game, "Hero", "run");
    calm(&mut game, 60 + late);
    tell(&mut game, "Hero", "drop");
    let down = calm(&mut game, 120);
    assert!(game.world().is_limp(1));
    let low = cape_there(&game)
        .iter()
        .map(|at| at.y)
        .fold(f32::MIN, f32::max);
    tell(&mut game, "Hero", "stop");
    tell(&mut game, "Hero", "up");
    let up = calm(&mut game, 240);
    assert!(!game.world().is_limp(1));
    // Then it hangs as on somebody who never fell. The legs go on running and swing it, through to the back in 3 to
    // 5 of 100 steps with both engines, fallen or not, so that one moment says nothing. The mean of
    // 240 steps does: over 16 starts 0.33 to 0.37 m behind with Rapier, 0.32 to 0.38 with ours, and
    // 0.28 to 0.38 with either for who never fell.
    wait(&mut game, 240);
    let mut end = Vec3::ZERO;
    for _ in 0..240 {
        step(&mut game);
        let now = cape(&game)[4];
        assert!(now.y < 0.8, "{now:?}");
        end += now * (1.0 / 240.0);
    }
    assert!(
        low < 0.6 && end.y < 0.6 && (0.25..0.45).contains(&end.z),
        "{low} {end:?}"
    );
    (down, up)
}
