//! Stage 6 on the solver whose crushed beams keep their force.
//!
//! The legacy solver's byte-identical CSV is `tests/solver.rs`. These tests check the
//! behaviour Lazlo asked for: a stable beam body, a box that stays crumpled, a car that
//! drives and crashes, and the same actions producing the same observation.

use crash_sim::format::parse;
use crash_sim::world::{Action, Backend, World};
use crash_sim::{Body, Config, Sim};
use std::fs;
use std::process::Command;

fn body(path: &str) -> Body {
    parse(&fs::read_to_string(path).unwrap()).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn physics() -> Config {
    Config {
        duration: 2.0,
        dt: 0.01,
        substeps: 10,
        gravity: 9.81,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    }
}

fn group_gap(sim: &Sim, body: &Body, a: &str, b: &str) -> f64 {
    let centroid = |name: &str| -> (f64, f64, f64) {
        let g = body
            .groups
            .iter()
            .find(|g| g.name == name)
            .unwrap_or_else(|| panic!("no group {name}"));
        let mut x = 0.0;
        let mut y = 0.0;
        let mut z = 0.0;
        for id in &g.nodes {
            let i = body.node_index(*id).unwrap();
            x += sim.pos[i].x;
            y += sim.pos[i].y;
            z += sim.pos[i].z;
        }
        let n = g.nodes.len() as f64;
        (x / n, y / n, z / n)
    };
    let (ax, ay, az) = centroid(a);
    let (bx, by, bz) = centroid(b);
    let (dx, dy, dz) = (ax - bx, ay - by, az - bz);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn max_node_speed(sim: &Sim) -> f64 {
    sim.vel.iter().map(|v| v.length()).fold(0.0, f64::max)
}

#[test]
fn plateau_cube_settles_without_exploding() {
    let cfg = Config {
        duration: 4.0,
        ..physics()
    };
    let mut world = World::cube(cfg, Backend::Plateau, 7);
    let mut fastest_after_3s: f64 = 0.0;
    let mut lowest = f64::MAX;
    let mut obs = world.observe();
    for _ in 0..400 {
        obs = world.step(Action::coast()).expect("cube stays finite");
        lowest = lowest.min(obs.min_y);
        if obs.t >= 3.0 {
            fastest_after_3s = fastest_after_3s.max(max_node_speed(&world.sim));
        }
    }
    assert!(
        obs.min_y.is_finite() && obs.speed_mps.is_finite(),
        "{obs:?}"
    );
    assert!(
        lowest >= -1.0e-3,
        "nodes went through the ground: min_y {lowest}"
    );
    assert!(
        (0.40..0.70).contains(&obs.y),
        "cube did not come to rest near its starting size, center y {}",
        obs.y
    );
    assert!(
        fastest_after_3s < 0.05,
        "still moving at {fastest_after_3s} m/s after 3 s"
    );
}

#[test]
fn plateau_box_crumples_and_stays_crumpled() {
    let plastic = body("scenarios/box_wall.bsn");
    let mut world = World::load(physics(), &plastic, Backend::Plateau, 1).unwrap();
    let start = group_gap(&world.sim, &plastic, "back", "front");
    assert!((start - 2.0).abs() < 1.0e-6, "start length {start}");
    for _ in 0..150 {
        world
            .step(Action::coast())
            .expect("plastic box stays finite");
    }
    let mid = group_gap(&world.sim, &plastic, "back", "front");
    for _ in 0..50 {
        world
            .step(Action::coast())
            .expect("plastic box stays finite");
    }
    let end = group_gap(&world.sim, &plastic, "back", "front");
    let crush = start - end;
    assert!(
        crush > 0.02,
        "box did not stay shorter: start {start} end {end} crush {crush}"
    );
    assert!(
        (end - mid).abs() < 5.0e-3,
        "crumple crept between 1.5 s and 2.0 s: mid {mid} end {end}"
    );
    assert!(crush < 1.0, "box was crushed flat: {crush}");
}

#[test]
fn plateau_elastic_box_does_not_stay_crumpled() {
    let elastic = body("scenarios/box_wall_elastic.bsn");
    let mut world = World::load(physics(), &elastic, Backend::Plateau, 1).unwrap();
    let start = group_gap(&world.sim, &elastic, "back", "front");
    for _ in 0..200 {
        world
            .step(Action::coast())
            .expect("elastic box stays finite");
    }
    let end = group_gap(&world.sim, &elastic, "back", "front");
    let crush = start - end;
    assert!(
        crush.abs() < 0.02,
        "elastic box kept a crumple of {crush} m (start {start} end {end})"
    );
}

#[test]
fn plateau_car_drives_then_a_wall_stops_it() {
    let cfg = physics();
    let car = body("scenarios/car_basic.bsn");
    let mut drive = World::load_car(cfg.clone(), &car, Backend::Plateau, 3).unwrap();
    let mut peak: f64 = 0.0;
    for _ in 0..200 {
        let obs = drive
            .step(Action {
                throttle: 1.0,
                brake: 0.0,
                steer: 0.0,
            })
            .expect("driven car stays finite");
        peak = peak.max(obs.speed_mps);
    }
    assert!(peak > 1.0, "full throttle for 2 s only reached {peak} m/s");

    let wall = body("scenarios/validation_wall.bsn");
    // The crush beams are explicit now, so this uses the same 0.1 ms step as the pulse
    // runs. The drive above stays at 1 ms: `car_basic` is soft enough for that step.
    let mut crash = World::load_car(
        Config {
            duration: 0.2,
            dt: 0.001,
            substeps: 10,
            gravity: 0.0,
            tilt: false,
            drop_height: 0.0,
            ..Config::default()
        },
        &wall,
        Backend::Plateau,
        4,
    )
    .unwrap();
    let before = group_gap(&crash.sim, &wall, "rear", "front");
    let v0 = crash.observe().speed_mps;
    for _ in 0..200 {
        crash.step(Action::coast()).expect("crash stays finite");
    }
    let after_speed = crash.observe().speed_mps;
    let after = group_gap(&crash.sim, &wall, "rear", "front");
    assert!(
        v0 > 10.0,
        "validation car should start near 15 m/s, was {v0}"
    );
    assert!(
        after_speed < v0 * 0.5,
        "wall did not slow the car: {v0} -> {after_speed}"
    );
    assert!(
        before - after > 0.01,
        "front did not shorten: {before} -> {after}"
    );
}

/// `sim`, `ref`, and `err` from one `metric` line. `err` is checked against `(sim - ref) / ref`.
fn metric_sim_ref_err(text: &str, name: &str) -> (f64, f64, f64) {
    let prefix = format!("metric {name} ");
    let line = text
        .lines()
        .find(|l| l.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no {prefix} in\n{text}"));
    let field = |key: &str| -> f64 {
        let raw = line
            .split(key)
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or_else(|| panic!("no {key} in {line}"));
        raw.parse().unwrap_or_else(|e| panic!("{line}: {e}"))
    };
    let sim = field("sim=");
    let refv = field("ref=");
    let err = field("err=");
    let recomputed = (sim - refv) / refv;
    assert!(
        (recomputed - err).abs() < 5.0e-4,
        "{line}: err {err} is not (sim-ref)/ref = {recomputed}"
    );
    (sim, refv, err)
}

/// Test A (Accent, 7504) and test B (Rio, 7751) with the cars already in the repo.
/// Nothing is refit between them. The asserted margin is 20% on delta-v and static crush.
/// The report itself is run with the frozen Stage 6 margins, so a miss on peak, duration
/// or OLC still prints `pulse: FAIL` instead of a widened margin turning it into `pulse: ok`.
#[test]
fn nhtsa_delta_v_and_crush_within_20_percent_on_a_and_held_out_b() {
    for (body, pulse, label) in [
        (
            "scenarios/validation_wall.bsn",
            "validation/test-a.pulse.csv",
            "A",
        ),
        (
            "scenarios/validation_wall_b.bsn",
            "validation/test-b.pulse.csv",
            "B",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_crash-sim"))
            .args([
                "--body",
                body,
                "--pulse-report",
                pulse,
                "--gravity",
                "0",
                "--duration",
                "0.2",
                "--dt",
                "0.001",
                "--substeps",
                "10",
                "--solver",
                "plateau",
                "--pulse-sensor",
                "sensor",
                "--pulse-crush-groups",
                "rear,front",
                "--pulse-cfc-shape",
                "60",
                "--pulse-cfc-int",
                "180",
                "--pulse-window",
                "0.15",
                "--pulse-threshold",
                "20",
                "--pulse-crush-tail",
                "0.05",
                "--setup-mass-tol",
                "0.01",
                "--setup-speed-tol",
                "0.005",
                "--margin-dv",
                "0.06",
                "--margin-peak",
                "0.18",
                "--margin-peak-time",
                "0.022",
                "--margin-duration",
                "0.10",
                "--margin-olc",
                "0.15",
                "--margin-static-crush",
                "0.20",
            ])
            .output()
            .expect("run crash-sim");
        let text = String::from_utf8(out.stdout).unwrap();
        let err_text = String::from_utf8(out.stderr).unwrap();
        let code = out.status.code();
        assert!(
            code == Some(0) || code == Some(1),
            "{label} exit {code:?}\n{text}\n{err_text}"
        );
        assert!(
            text.contains("contact_s=0.") && text.contains("ground_contacts_in_window=0"),
            "{label} did not hit the wall cleanly\n{text}\n{err_text}"
        );
        let (_, _, dv) = metric_sim_ref_err(&text, "dv_mps");
        let (_, _, crush) = metric_sim_ref_err(&text, "static_crush_m");
        let (_, _, peak) = metric_sim_ref_err(&text, "peak_mps2");
        assert!(
            dv.abs() <= 0.20,
            "{label} delta-v error {dv:+.4} is outside 20%\n{text}"
        );
        assert!(
            crush.abs() <= 0.20,
            "{label} crush error {crush:+.4} is outside 20%\n{text}"
        );
        eprintln!("{label} dv_err={dv:+.4} crush_err={crush:+.4} peak_err={peak:+.4}");
    }
}

/// A beam with both a yield strain and a break strain must be able to break. The rest length
/// flows inside the step; the break check has to see the length against the rest
/// from before that flow, or the strain stays at the yield strain and the beam never breaks.
#[test]
fn plateau_break_is_judged_before_plastic_flow() {
    let pulled = "bsn 1
material m stiffness 20000 damping 0 yield_strain 0.005 break_strain 0.015
node 0 0 1 0 mass 1
node 1 1 1 0 mass 1
beam 0 1 m
group left 0
group right 1
velocity left -10 0 0
velocity right 10 0 0
";
    let mut world = World::load(step_cfg(), &parse(pulled).unwrap(), Backend::Plateau, 1).unwrap();
    let obs = world.step(Action::coast()).expect("finite");
    assert_eq!(
        obs.broken_beams, 1,
        "20 m/s of separation over 1 ms stretches a 1 m beam by about 0.02, past break 0.015; \
         plastic flow must not hide that. strain {}",
        obs.max_beam_strain
    );

    // Under the break strain: the beam stays in one piece.
    let yielded = pulled.replace(
        "velocity left -10 0 0\nvelocity right 10 0 0\n",
        "velocity left -2.5 0 0\nvelocity right 2.5 0 0\n",
    );
    let mut world = World::load(step_cfg(), &parse(&yielded).unwrap(), Backend::Plateau, 1).unwrap();
    let obs = world.step(Action::coast()).expect("finite");
    assert_eq!(
        obs.broken_beams, 0,
        "5 m/s of separation is about 0.005 strain, at yield and under break 0.015"
    );
}

/// Compression flows at a constant force `k * yield * rest0`, not a force that falls with the
/// current length. Two samples taken at different shortenings have to agree.
#[test]
fn compressive_force_stays_on_a_plateau() {
    let text = "bsn 1
material m stiffness 1000 damping 0 yield_strain 0.05
node 0 0 1 0 mass 1
node 1 1 1 0 mass 1
beam 0 1 m
group a 0
group b 1
velocity a 5 0 0
velocity b -5 0 0
";
    let body = parse(text).unwrap();
    let mut world = World::load(step_cfg(), &body, Backend::Plateau, 1).unwrap();
    let mut forces = Vec::new();
    for _ in 0..300 {
        world.step(Action::coast()).expect("finite");
        let len = (world.sim.pos[1] - world.sim.pos[0]).length();
        let rest = world.sim.beams[0].rest;
        if rest < 0.9 {
            forces.push((rest, 1000.0 * (len - rest)));
        }
    }
    assert!(
        forces.len() >= 2,
        "the beam never flowed: rest stayed {}",
        world.sim.beams[0].rest
    );
    let plateau = -1000.0 * 0.05 * 1.0;
    let (rest_a, force_a) =
        forces.iter().copied().fold(
            (f64::MAX, 0.0),
            |best, s| {
                if s.0 < best.0 {
                    s
                } else {
                    best
                }
            },
        );
    let (rest_b, force_b) =
        forces.iter().copied().fold(
            (f64::MIN, 0.0),
            |best, s| {
                if s.0 > best.0 {
                    s
                } else {
                    best
                }
            },
        );
    assert!(
        (rest_a - rest_b).abs() > 0.02,
        "need two different shortenings, got rest {rest_a} (force {force_a}) and {rest_b} (force {force_b})"
    );
    for (rest, force) in [(rest_a, force_a), (rest_b, force_b)] {
        let err = (force - plateau).abs() / plateau.abs();
        assert!(
            err < 0.01,
            "force {force} at rest {rest} is not within 1% of the plateau {plateau} (err {err})"
        );
    }
}

fn step_cfg() -> Config {
    Config {
        duration: 0.01,
        dt: 0.001,
        substeps: 1,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    }
}

/// `unload_return` changes `Beam::rest` after the step. This solver puts its own rest length
/// back on the next step, so the body is refused instead of quietly dropping the hysteresis.
#[test]
fn plateau_refuses_unload_return() {
    let text = "bsn 1
material m stiffness 20000 damping 20 yield_strain 0.02 unload_return 0.5
node 0 0 1 0 mass 1
node 1 1 1 0 mass 1
beam 0 1 m
";
    let err = match World::load(step_cfg(), &parse(text).unwrap(), Backend::Plateau, 1) {
        Ok(_) => panic!("unload_return must be refused"),
        Err(err) => err,
    };
    assert!(
        err.contains("unload_return"),
        "refusal should name unload_return, got {err}"
    );
    // The same body still runs on the legacy solver, which does apply the shift.
    crash_sim::Sim::from_body(step_cfg(), &parse(text).unwrap()).expect("legacy accepts unload");
}

/// The Accent's static crush must come from the beams. A rest ratio near 0.05 would mean a
/// beam had been stopped by an old plastic-strain cap. `finish_contacts` also projects a node
/// the wheel-axis correction left inside a plane back out, so none should stay 2 mm inside.
#[test]
fn plateau_accent_crush_is_not_pinned_at_the_plastic_cap() {
    let cfg = Config {
        duration: 0.2,
        dt: 0.001,
        substeps: 10,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let car = body("scenarios/validation_wall.bsn");
    let mut world = World::load_car(cfg, &car, Backend::Plateau, 1).unwrap();
    let mut deepest = 0.0_f64;
    for _ in 0..200 {
        world.step(Action::coast()).expect("accent stays finite");
        for p in &world.sim.pos {
            for pl in &world.sim.planes {
                deepest = deepest.max(-pl.distance(*p));
            }
        }
    }
    let min_ratio = world
        .sim
        .beams
        .iter()
        .zip(&world.sim.rest0)
        .map(|(b, r0)| b.rest / r0)
        .fold(f64::INFINITY, f64::min);
    eprintln!("accent min rest/rest0={min_ratio:.4} max_penetration_m={deepest:.6}");
    assert!(
        min_ratio > 0.06,
        "edge_plastic_max 0.95 is binding: min rest/rest0 {min_ratio}, penetration {deepest} m"
    );
    assert!(
        deepest < 0.002,
        "a node stayed {deepest} m inside a plane after the step; the wheel-axis correction is not projected back out"
    );
}

#[test]
fn same_seed_and_actions_match() {
    let cfg = Config {
        duration: 1.0,
        ..physics()
    };
    let mut a = World::cube(cfg.clone(), Backend::Plateau, 11);
    let mut b = World::cube(cfg, Backend::Plateau, 11);
    for _ in 0..30 {
        let oa = a.step(Action::coast()).unwrap();
        let ob = b.step(Action::coast()).unwrap();
        assert_eq!(oa.x.to_bits(), ob.x.to_bits());
        assert_eq!(oa.y.to_bits(), ob.y.to_bits());
        assert_eq!(oa.z.to_bits(), ob.z.to_bits());
        assert_eq!(oa.speed_mps.to_bits(), ob.speed_mps.to_bits());
    }
}
