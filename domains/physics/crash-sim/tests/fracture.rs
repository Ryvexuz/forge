//! Opt-in fracture: axial force, spot-weld tear, and a blade cut.
//! Thresholds are the file's numbers. Two runs of one input match bit for bit.
//! Energy assertions use exact binary values (masses, stiffness and speeds are
//! dyadic), so they do not depend on a platform hash.

use crash_sim::format::parse;
use crash_sim::{fracture_events_text, run_body_report, Config, FractureEvent, FractureKind, Sim};
use std::process::Command;

mod run_tmp;

fn cfg() -> Config {
    Config {
        dt: 0.001,
        substeps: 1,
        gravity: 0.0,
        duration: 1.0,
        ..Config::default()
    }
}

fn sim(text: &str) -> Sim {
    Sim::from_body(cfg(), &parse(text).unwrap()).unwrap()
}

fn bits(v: crash_sim::vec3::Vec3) -> [u64; 3] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

fn pair(extra: &str) -> String {
    format!(
        "bsn 1\nmaterial m stiffness 100 damping 0{extra}\nnode 0 0 2 0 mass 1\nnode 1 1 2 0 mass 1\nbeam 0 1 m\n"
    )
}

#[test]
fn force_fracture_removes_the_elastic_energy_and_leaves_momentum_alone() {
    let mut sim = sim(&pair(" fail_force 40"));
    sim.pos[1].x = 1.5;
    let energy = sim.total_energy();
    assert_eq!(energy.to_bits(), 12.5f64.to_bits());
    let vel = sim.vel.clone();
    assert_eq!(sim.apply_force_fracture(1, 0.001), 1);
    assert!(
        sim.breaks.is_empty(),
        "a force fracture is not a strain break"
    );
    assert!(sim.broken[0]);
    assert_eq!(sim.sample().broken_beams, 1);
    let event = sim.fractures[0];
    assert_eq!(event.kind, FractureKind::Force);
    assert_eq!(event.index, 0);
    assert_eq!(event.t.to_bits(), 0.001f64.to_bits());
    assert_eq!(event.amount.to_bits(), 50.0f64.to_bits());
    assert_eq!(event.strain.to_bits(), 0.5f64.to_bits());
    assert_eq!(sim.total_energy().to_bits(), 0.0f64.to_bits());
    assert_eq!(energy - sim.total_energy(), 12.5);
    assert_eq!(bits(sim.vel[0]), bits(vel[0]));
    assert_eq!(bits(sim.vel[1]), bits(vel[1]));
}

#[test]
fn compression_fractures_a_member_and_a_force_under_the_limit_does_not() {
    let mut crushed = sim(&pair(" fail_force 40"));
    crushed.pos[1].x = 0.5;
    assert_eq!(crushed.apply_force_fracture(1, 0.001), 1);
    assert_eq!(crushed.fractures[0].amount.to_bits(), (-50.0f64).to_bits());

    let mut mild = sim(&pair(" fail_force 40"));
    mild.pos[1].x = 1.25;
    let energy = mild.total_energy();
    assert_eq!(energy.to_bits(), 3.125f64.to_bits());
    assert_eq!(mild.apply_force_fracture(1, 0.001), 0);
    assert!(mild.fractures.is_empty());
    assert!(!mild.broken[0]);
    assert_eq!(mild.total_energy().to_bits(), energy.to_bits());
}

#[test]
fn a_beam_without_fail_force_does_not_fracture() {
    let mut sim = sim(&pair(""));
    sim.pos[1].x = 1.25;
    assert_eq!(sim.apply_force_fracture(1, 0.001), 0);
    assert!(!sim.broken[0]);
}

#[test]
fn a_strain_break_wins_when_the_force_limit_is_also_passed() {
    let mut sim = sim(&pair(" break_strain 0.01 fail_force 1"));
    sim.pos[1].x = 1.5;
    sim.advance();
    assert_eq!(sim.breaks.len(), 1);
    assert!(
        sim.fractures.is_empty(),
        "the strain break is the only event: {:?}",
        sim.fractures
    );
    assert!(sim.broken[0]);
}

#[test]
fn a_fractured_beam_applies_no_further_force() {
    let mut sim = sim(&pair(" fail_force 40"));
    sim.pos[1].x = 1.5;
    sim.advance();
    assert_eq!(sim.fractures.len(), 1);
    let rel = (sim.vel[1].x - sim.vel[0].x).to_bits();
    for _ in 0..20 {
        sim.advance();
        assert_eq!((sim.vel[1].x - sim.vel[0].x).to_bits(), rel);
        assert_eq!(sim.fractures.len(), 1);
    }
}

fn weld_text(strength: f64) -> String {
    format!(
        "bsn 4\nmaterial m stiffness 100 damping 0\nnode 0 0 2 0 mass 1\nnode 1 1 2 0 mass 1\nweld 0 1 strength {strength} stiffness 100\n"
    )
}

#[test]
fn a_weld_tears_in_tension_only_and_drops_its_elastic_energy() {
    let mut pulled = sim(&weld_text(40.0));
    pulled.pos[1].x = 1.5;
    assert_eq!(pulled.total_energy().to_bits(), 12.5f64.to_bits());
    let vel = pulled.vel.clone();
    assert_eq!(pulled.apply_weld_tears(1, 0.001), 1);
    assert!(pulled.welds[0].torn);
    assert_eq!(pulled.fractures[0].kind, FractureKind::WeldTear);
    assert_eq!(pulled.fractures[0].amount.to_bits(), 50.0f64.to_bits());
    assert_eq!(pulled.total_energy().to_bits(), 0.0f64.to_bits());
    assert_eq!(bits(pulled.vel[0]), bits(vel[0]));
    assert_eq!(bits(pulled.vel[1]), bits(vel[1]));
    assert_eq!(pulled.sample().broken_beams, 0, "a weld is not a beam");

    let mut crushed = sim(&weld_text(40.0));
    crushed.pos[1].x = 0.5;
    assert_eq!(crushed.apply_weld_tears(1, 0.001), 0);
    assert!(!crushed.welds[0].torn);
    assert_eq!(crushed.total_energy().to_bits(), 12.5f64.to_bits());
}

#[test]
fn a_weld_kick_is_an_internal_force() {
    let mut sim = sim(&weld_text(1.0e6));
    sim.pos[1].x = 1.5;
    // h = 1/8, force = 50 N, so each node changes speed by 6.25 m/s. Both factors are dyadic.
    sim.kick_welds(0.125);
    assert_eq!(sim.vel[0].x.to_bits(), 6.25f64.to_bits());
    assert_eq!(sim.vel[1].x.to_bits(), (-6.25f64).to_bits());
    assert_eq!(sim.vel[0].y.to_bits(), 0.0f64.to_bits());
    let momentum = sim.mass[0] * sim.vel[0].x + sim.mass[1] * sim.vel[1].x;
    assert_eq!(momentum.to_bits(), 0.0f64.to_bits());
    assert!(!sim.welds[0].torn, "the kick does not itself tear");
}

#[test]
fn a_torn_weld_then_applies_no_force() {
    let mut sim = sim(&weld_text(40.0));
    sim.pos[1].x = 1.5;
    sim.apply_weld_tears(1, 0.001);
    sim.kick_welds(0.001);
    assert_eq!(bits(sim.vel[0]), bits(crash_sim::vec3::Vec3::ZERO));
    assert_eq!(bits(sim.vel[1]), bits(crash_sim::vec3::Vec3::ZERO));
}

#[test]
fn a_stiff_weld_is_refused_by_the_step_limit_and_a_mild_one_is_not() {
    let stiff = "bsn 4\nmaterial m stiffness 1 damping 0\nnode 0 0 2 0 mass 1\nnode 1 1 2 0 mass 1\nweld 0 1 strength 1 stiffness 1000000000000\n";
    let err = match Sim::from_body(Config::default(), &parse(stiff).unwrap()) {
        Ok(_) => panic!("a weld of 1e12 N/m was accepted"),
        Err(e) => e,
    };
    assert!(err.contains("stability limit"), "{err}");
    Sim::from_body(Config::default(), &parse(&weld_text(10.0)).unwrap()).unwrap();
}

fn blade(energy: f64, radius: f64) -> String {
    format!(
        "bsn 4\nmaterial m stiffness 100 damping 0\nnode 0 -1 2 0 mass 1\nnode 1 1 2 0 mass 1\nbeam 0 1 m\ncut 0 1 0 0 3 0 radius {radius} energy {energy}\n"
    )
}

fn approaching(energy: f64) -> Sim {
    let mut sim = sim(&blade(energy, 0.1));
    sim.vel[0] = crash_sim::vec3::Vec3::new(3.0, 0.0, 2.0);
    sim.vel[1] = crash_sim::vec3::Vec3::new(0.0, 0.0, 2.0);
    sim
}

#[test]
fn a_cut_spends_its_fracture_energy_and_keeps_the_tangential_velocity() {
    let mut sim = approaching(3.0);
    let tangent = sim.vel[0].x.to_bits();
    assert_eq!(sim.apply_cuts(1, 0.001), 1);
    assert!(sim.broken[0]);
    assert_eq!(sim.vel[0].x.to_bits(), tangent);
    assert_eq!(sim.vel[0].z.to_bits(), 1.0f64.to_bits());
    assert_eq!(sim.vel[1].z.to_bits(), 1.0f64.to_bits());
    assert_eq!(sim.vel[1].x.to_bits(), 0.0f64.to_bits());
    let event = sim.fractures[0];
    assert_eq!(
        event,
        FractureEvent {
            t: 0.001,
            kind: FractureKind::Cut,
            index: 0,
            strain: 0.0,
            amount: 3.0,
        }
    );
    // Normal kinetic energy was 4 J. The blade took 3 J. Tangential kinetic
    // energy of node 0 (0.5 * 9) is untouched, so the total is 5.5 J.
    assert_eq!(sim.total_energy().to_bits(), 5.5f64.to_bits());
    let normal = sim.mass[0] * sim.vel[0].z + sim.mass[1] * sim.vel[1].z;
    assert_eq!(normal.to_bits(), 2.0f64.to_bits());
}

#[test]
fn a_cut_that_spends_every_joule_stops_the_normal_motion() {
    let mut sim = approaching(4.0);
    assert_eq!(sim.apply_cuts(1, 0.001), 1);
    assert_eq!(sim.vel[0].z.to_bits(), 0.0f64.to_bits());
    assert_eq!(sim.vel[1].z.to_bits(), 0.0f64.to_bits());
    assert_eq!(sim.vel[0].x.to_bits(), 3.0f64.to_bits());
}

#[test]
fn a_blade_miss_or_a_shortfall_of_energy_changes_nothing() {
    let mut miss = approaching(3.0);
    miss.pos[0].z = 5.0;
    miss.pos[1].z = 5.0;
    let vel = miss.vel.clone();
    assert_eq!(miss.apply_cuts(1, 0.001), 0);
    assert!(!miss.broken[0]);
    assert_eq!(bits(miss.vel[0]), bits(vel[0]));
    assert_eq!(bits(miss.vel[1]), bits(vel[1]));

    let mut poor = approaching(5.0);
    let vel = poor.vel.clone();
    assert_eq!(poor.apply_cuts(1, 0.001), 0);
    assert_eq!(bits(poor.vel[0]), bits(vel[0]));
    assert_eq!(bits(poor.vel[1]), bits(vel[1]));
    assert!(!poor.broken[0]);
}

#[test]
fn the_first_blade_in_file_order_is_the_one_that_cuts() {
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\nnode 0 -1 2 0 mass 1\nnode 1 1 2 0 mass 1\nbeam 0 1 m\ncut 0 1 0 0 3 0 radius 0.1 energy 3\ncut 0 0 0 0 4 0 radius 0.1 energy 1\n";
    let mut sim = sim(text);
    sim.vel[0].z = 2.0;
    sim.vel[1].z = 2.0;
    assert_eq!(sim.apply_cuts(1, 0.001), 1);
    assert_eq!(sim.fractures.len(), 1);
    assert_eq!(sim.fractures[0].amount.to_bits(), 3.0f64.to_bits());
    assert_eq!(sim.vel[0].z.to_bits(), 1.0f64.to_bits());
}

#[test]
fn two_beams_are_cut_in_index_order() {
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\n\
node 0 -1 2 0 mass 1\nnode 1 1 2 0 mass 1\nnode 2 -1 4 0 mass 1\nnode 3 1 4 0 mass 1\n\
beam 0 1 m\nbeam 2 3 m\ncut 0 0 0 0 6 0 radius 0.1 energy 3\n";
    let mut sim = sim(text);
    for v in &mut sim.vel {
        v.z = 2.0;
    }
    assert_eq!(sim.apply_cuts(1, 0.001), 2);
    assert_eq!(sim.fractures[0].index, 0);
    assert_eq!(sim.fractures[1].index, 1);
    assert!(sim.broken[0] && sim.broken[1]);
}

#[test]
fn a_blade_does_not_cut_a_weld() {
    let text = "bsn 4\nmaterial m stiffness 1 damping 0\nnode 0 -1 2 0 mass 1\nnode 1 1 2 0 mass 1\nweld 0 1 strength 10 stiffness 100\ncut 0 1 0 0 3 0 radius 0.1 energy 1\n";
    let mut sim = sim(text);
    sim.vel[0].z = 2.0;
    sim.vel[1].z = 2.0;
    assert_eq!(sim.apply_cuts(1, 0.001), 0);
    assert!(!sim.welds[0].torn);
    assert!(sim.fractures.is_empty());
}

#[test]
fn a_moving_beam_is_cut_once_and_the_run_repeats_bit_for_bit() {
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\nnode 0 -1 2 0 mass 1\nnode 1 1 2 0 mass 1\nbeam 0 1 m\ncut 0 1 0.5 0 3 0.5 radius 0.2 energy 3\ngroup both 0 1\nvelocity both 0 0 2\n";
    let once = || {
        let mut sim = sim(text);
        sim.vel[0].z = 2.0;
        sim.vel[1].z = 2.0;
        for _ in 0..400 {
            sim.advance();
        }
        sim
    };
    let a = once();
    let b = once();
    assert_eq!(a.fractures.len(), 1);
    assert_eq!(a.fractures, b.fractures);
    assert_eq!(a.broken, b.broken);
    assert_eq!(a.vel[0].z.to_bits(), 1.0f64.to_bits());
    assert_eq!(a.vel[1].z.to_bits(), 1.0f64.to_bits());
    for i in 0..a.pos.len() {
        assert_eq!(bits(a.pos[i]), bits(b.pos[i]));
        assert_eq!(bits(a.vel[i]), bits(b.vel[i]));
    }
    let report_a = run_body_report(&cfg(), &parse(text).unwrap());
    let report_b = run_body_report(&cfg(), &parse(text).unwrap());
    assert!(report_a.result.is_ok(), "{:?}", report_a.result);
    assert_eq!(report_a.fractures.len(), 1);
    assert_eq!(report_a.fractures, report_b.fractures);
}

#[test]
fn too_little_energy_lets_the_beam_pass_the_blade_uncut() {
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\nnode 0 -1 2 0 mass 1\nnode 1 1 2 0 mass 1\nbeam 0 1 m\ncut 0 1 0.5 0 3 0.5 radius 0.2 energy 100\n";
    let mut sim = sim(text);
    sim.vel[0].z = 2.0;
    sim.vel[1].z = 2.0;
    for _ in 0..400 {
        sim.advance();
    }
    assert!(sim.fractures.is_empty());
    assert!(!sim.broken[0]);
    assert_eq!(sim.vel[0].z.to_bits(), 2.0f64.to_bits());
    assert_eq!(sim.vel[1].z.to_bits(), 2.0f64.to_bits());
}

#[test]
fn fracture_event_text_is_stable() {
    let text = fracture_events_text(&[
        FractureEvent {
            t: 0.001,
            kind: FractureKind::Force,
            index: 2,
            strain: 0.5,
            amount: 50.0,
        },
        FractureEvent {
            t: 0.002,
            kind: FractureKind::WeldTear,
            index: 0,
            strain: 0.0,
            amount: 12.5,
        },
        FractureEvent {
            t: 0.003,
            kind: FractureKind::Cut,
            index: 1,
            strain: 0.0,
            amount: 3.0,
        },
    ]);
    assert_eq!(
        text,
        "fracture t=0.0010 beam=2 force=50.000000 strain=0.500000\n\
tear t=0.0020 weld=0 force=12.500000\n\
cut t=0.0030 beam=1 energy=3.000000 strain=0.000000\n"
    );
}

#[test]
fn the_nhtsa_cars_do_not_opt_in() {
    for name in [
        "validation_car.bsn",
        "validation_car_b.bsn",
        "validation_wall.bsn",
        "validation_wall_b.bsn",
        "validation_wall_m5.bsn",
        "validation_wall_b_m5.bsn",
    ] {
        let path = format!("{}/scenarios/{name}", env!("CARGO_MANIFEST_DIR"));
        let body = parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(body.welds.is_empty(), "{name}");
        assert!(body.cuts.is_empty(), "{name}");
        assert!(
            body.materials.iter().all(|m| m.fail_force.is_none()),
            "{name}"
        );
    }
}

#[test]
fn events_flag_prints_a_fracture_line_and_leaves_the_cube_alone() {
    let path = run_tmp::run_tmp().join("force_fracture.bsn");
    let mut body = parse(&pair(" fail_force 40")).unwrap();
    // Start already past the force, at a strain the 50% check still accepts.
    body.nodes[1].pos.x = 1.5;
    body.beams[0].rest = 1.0;
    std::fs::write(&path, crash_sim::format::write(&body)).unwrap();
    let bin = env!("CARGO_BIN_EXE_crash-sim");
    let out = Command::new(bin)
        .args([
            "--body",
            path.to_str().unwrap(),
            "--duration",
            "0.01",
            "--dt",
            "0.001",
            "--substeps",
            "1",
            "--gravity",
            "0",
            "--events",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("fracture t="),
        "missing fracture line:\n{text}"
    );
    assert!(!text.lines().any(|l| l.starts_with("break ")), "{text}");
    let rows: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("0.") || l.starts_with("t,"))
        .collect();
    assert!(rows.iter().any(|r| r.ends_with(",1")), "{text}");

    let cube = Command::new(bin)
        .args(["--events", "--duration", "0.05"])
        .output()
        .unwrap();
    let plain = Command::new(bin)
        .args(["--duration", "0.05"])
        .output()
        .unwrap();
    assert_eq!(cube.stdout, plain.stdout);
}
