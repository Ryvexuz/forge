//! Workers of the example game who are pushed and keep their balance, or do not.

use foundation::vec::Vec3;
use game_runtime::world::Game;
use game_script::{CarryHost as _, GameHost as _, LimpHost as _};

use crate::limp::{FLOOR, tell, worker, workers};
use crate::support::{position, step, wait};

pub const PUSHED: &str = r#"
function on_event(name)
    if name == "walk" then
        entity.velocity = vector.create(1, 0, 0)
        return
    end
    local way = entity:get("way")
    entity:flinch({
        push = vector.create(math.sin(way), 0, math.cos(way)) * entity:get("force"),
        at = entity.position + vector.create(0, 0.45, 0),
        balance = true,
    })
end
"#;

fn joint(game: &Game, n: u64, name: &str) -> Vec3 {
    game.world().joint_place(n + 200, name).unwrap().translation
}

/// How it went for somebody.
struct Went {
    steps: usize,
    /// Until it was over.
    took: usize,
    limp: bool,
    /// The most that both feet moved in a step while one of them had to stand.
    slid: f32,
    far: Vec3,
}

/// Pushes all workers and looks on until each of them stands or falls.
fn push(game: &mut Game, count: u64) -> Vec<Went> {
    let feet = |game: &Game, n: u64| ["foot.l", "foot.r"].map(|foot| joint(game, n, foot));
    let at = |game: &Game, n: u64| position(game, &format!("Worker {n}"));
    let began: Vec<_> = (1..=count).map(|n| (at(game, n), feet(game, n))).collect();
    let mut all: Vec<Went> = Vec::new();
    for n in 1..=count {
        tell(game, &format!("Worker {n}"), "push");
        all.push(Went {
            steps: 0,
            took: 0,
            limp: false,
            slid: 0.0,
            far: Vec3::ZERO,
        });
    }
    let mut before: Vec<_> = began.iter().map(|(_, feet)| *feet).collect();
    let mut lifted = vec![[false; 2]; count as usize];
    for i in 1..240 {
        step(game);
        for (n, went) in (1..=count).zip(&mut all) {
            let here = n as usize - 1;
            let world = game.world();
            if went.took > 0 || !world.is_unsteady(n) {
                if went.took == 0 {
                    (went.took, went.limp) = (i, world.is_limp(n));
                    went.far = at(game, n) - began[here].0;
                }
                continue;
            }
            let now = feet(game, n);
            let off = [0, 1].map(|foot| (now[foot] - before[here][foot]).length());
            went.slid = went.slid.max(off[0].min(off[1]));
            for foot in 0..2 {
                let up = now[foot].y > began[here].1[foot].y + 0.01;
                went.steps += usize::from(up && !lifted[here][foot]);
                lifted[here][foot] = up;
            }
            before[here] = now;
        }
    }
    all
}

#[test]
fn whoever_is_pushed_steps_after_it_or_falls() {
    let mut body = FLOOR.to_owned();
    // Newton seconds on 80 kg.
    let forces = [8.0, 60.0, 96.0, 180.0];
    let mut all = Vec::new();
    for force in forces {
        for eighth in 0..8 {
            let n = all.len() as u64 + 1;
            let way = eighth as f32 * std::f32::consts::FRAC_PI_4;
            let at = format!("{} 0.9 {}", eighth * 5, all.len() / 8 * 5);
            let rest = format!("  property way number {way}\n  property force number {force}\n");
            body += &worker(n, &at, &rest);
            all.push((force, Vec3::new(way.sin(), 0.0, way.cos())));
        }
    }
    let (_folder, mut game) = workers("balance", PUSHED, &body);
    wait(&mut game, 20);
    let figure = |game: &Game, n: u64| {
        let at = position(game, &format!("Worker {n}"));
        ["head", "forearm.l", "foot.l", "foot.r"].map(|name| joint(game, n, name) - at)
    };
    let stood: Vec<_> = (1..=all.len() as u64).map(|n| figure(&game, n)).collect();
    let went = push(&mut game, all.len() as u64);
    for (at, ((force, way), went)) in all.iter().zip(&went).enumerate() {
        let far = went.far.dot(*way);
        println!(
            "{force} {way:?}: limp {}, {} steps, {far:.2} m, {} steps of time, slid {:.4}",
            went.limp, went.steps, went.took, went.slid
        );
        assert_eq!(went.limp, *force > 150.0);
        // The foot that stands does not slide.
        if !went.limp {
            assert!(went.slid < 0.005, "{}", went.slid);
            assert!(went.took < 180, "{}", went.took);
            let now = figure(&game, at as u64 + 1);
            for (was, now) in stood[at].iter().zip(now) {
                assert!((*was - now).length() < 0.03, "{was:?} {now:?}");
            }
        }
        match *force {
            8.0 => assert!(went.steps == 0 && far.abs() < 0.06),
            96.0 => assert!(went.steps >= 2 && far > 0.6),
            _ => {}
        }
    }
}

#[test]
fn walls_stop_a_stumble_edges_end_it_and_lifts_take_it_along() {
    let pushed = "  property way number 0\n  property force number 96\n";
    let body = format!(
        "entity 50 \"Floor\"\n  position 0 -0.5 0\n  collider box 60 1 10 static\n\
         entity 51 \"Wall\"\n  position 0 1 0.9\n  collider box 3 2 0.6 static\n\
         entity 52 \"Lift\"\n  position 40 0 0\n  collider box 6 1 6 kinematic\n  script lift\n\
         {}{}{}",
        worker(1, "0 0.9 0", pushed),
        worker(2, "10 0.9 4.5", pushed),
        worker(3, "40 1.4 0", pushed),
    );
    let body = body.replace("  script lift\n", "  script catches\n");
    let script = format!(
        "{PUSHED}\nfunction start()\n    if entity.name == \"Lift\" then\n        entity.velocity = vector.create(1, 0, 0)\n    end\nend\n"
    );
    let (_folder, mut game) = workers("balance-walls", &script, &body);
    wait(&mut game, 20);
    let went = push(&mut game, 3);
    let [wall, edge, lift] = &went[..] else {
        panic!("three");
    };
    assert!(!wall.limp && wall.far.z < 0.3, "{}", wall.far.z);
    assert!(edge.limp && edge.far.z < 1.2, "{}", edge.far.z);
    // On the lift it goes like on the ground.
    assert!(
        !lift.limp && (0.6..1.6).contains(&lift.far.z),
        "{}",
        lift.far.z
    );
    let rides = lift.took as f32 / 60.0;
    assert!((lift.far.x - rides).abs() < 0.25, "{} {rides}", lift.far.x);
}

#[test]
fn scripts_steer_again_when_somebody_stands() {
    let body = FLOOR.to_owned()
        + &worker(
            1,
            "0 0.9 0",
            "  property way number 0\n  property force number 60\n",
        );
    let (_folder, mut game) = workers("balance-steer", PUSHED, &body);
    wait(&mut game, 20);
    tell(&mut game, "Worker 1", "push");
    wait(&mut game, 3);
    let velocity = |game: &Game| game.world().velocity(1).unwrap();
    assert!(game.world().is_unsteady(1));
    tell(&mut game, "Worker 1", "walk");
    wait(&mut game, 3);
    // The script asks for a whole metre per second. Feet that do not stand side by side give a bit.
    assert!(velocity(&game).x.abs() < 0.15, "{:?}", velocity(&game));
    let mut waited = 0;
    while game.world().is_unsteady(1) {
        step(&mut game);
        waited += 1;
        assert!(waited < 200);
    }
    wait(&mut game, 10);
    assert!(velocity(&game).length() < 0.01);
    tell(&mut game, "Worker 1", "walk");
    wait(&mut game, 10);
    assert!((velocity(&game).x - 1.0).abs() < 0.01);
}
