//! A seam can halve a chassis slice. Thresholds are the file's numbers.
//! Masses, stiffnesses and speeds are dyadic, so the books compare bit for bit.
//! Rio 7751 is not opened. Accent 7504 is only checked for the absence of a seam.

use crash_sim::format::parse;
use crash_sim::format::SeamMode;
use crash_sim::vec3::Vec3;
use crash_sim::{split_events_text, Config, Sim, SplitEvent};
use std::process::Command;

fn cfg() -> Config {
    Config {
        dt: 0.001,
        substeps: 1,
        gravity: 0.0,
        duration: 1.0,
        ..Config::default()
    }
}

fn load(text: &str) -> Sim {
    Sim::from_body(cfg(), &parse(text).unwrap()).unwrap()
}

fn bits(v: Vec3) -> [u64; 3] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

fn total_mass(sim: &Sim) -> f64 {
    sim.mass.iter().copied().sum()
}

fn total_momentum(sim: &Sim) -> Vec3 {
    sim.vel
        .iter()
        .zip(&sim.mass)
        .map(|(v, m)| *v * *m)
        .fold(Vec3::ZERO, |a, b| a + b)
}

/// The event's masses sum to the body, and its residual is the momentum the
/// pass removed. `after` matches the nodes now.
fn assert_books(sim: &Sim, event: &SplitEvent) {
    assert!(event.mass_a > 0.0 && event.mass_b > 0.0);
    assert_eq!(
        (event.mass_a + event.mass_b).to_bits(),
        total_mass(sim).to_bits()
    );
    let before = event.momentum_a_before + event.momentum_b_before;
    let after = event.momentum_a_after + event.momentum_b_after;
    assert_eq!(bits(before - after), bits(event.residual));
    assert_eq!(bits(after), bits(total_momentum(sim)));
}

/// Eight nodes, floor and roof, left and right, rear and front. x forward, y up, z right.
fn chassis(material: &str, beams: &str, seam: &str) -> String {
    format!(
        "bsn 4\nmaterial m {material}\n\
node 0 0 2 -1 mass 1\nnode 1 1 2 -1 mass 1\n\
node 2 0 3 -1 mass 1\nnode 3 1 3 -1 mass 1\n\
node 4 0 2 1 mass 1\nnode 5 1 2 1 mass 1\n\
node 6 0 3 1 mass 1\nnode 7 1 3 1 mass 1\n\
{beams}\
{seam}\n"
    )
}

fn box_beams() -> &'static str {
    "beam 0 1 m\nbeam 2 3 m\nbeam 4 5 m\nbeam 6 7 m\n\
beam 0 4 m\nbeam 1 5 m\nbeam 2 6 m\nbeam 3 7 m\n\
beam 0 2 m\nbeam 1 3 m\nbeam 4 6 m\nbeam 5 7 m\n"
}

fn stretch_front(sim: &mut Sim) {
    for id in [1, 3, 5, 7] {
        sim.pos[id].x = 1.5;
    }
}

#[test]
fn pulling_the_front_off_drops_the_section_energy_and_keeps_the_momentum() {
    let text = chassis(
        "stiffness 100 damping 0",
        box_beams(),
        "seam pull through 0.5 2 0 normal 1 0 0 strength 150",
    );
    let mut sim = load(&text);
    stretch_front(&mut sim);
    assert_eq!(sim.total_energy().to_bits(), 50.0f64.to_bits());
    let vel = sim.vel.clone();
    assert_eq!(sim.apply_halves(1, 0.001), 1);
    let event = sim.splits[0].clone();
    assert_eq!(event.mode, crash_sim::format::SeamMode::Pull);
    assert_eq!(event.amount.to_bits(), 200.0f64.to_bits());
    assert_eq!(event.members, 4);
    assert_eq!(event.mass_a.to_bits(), 4.0f64.to_bits());
    assert_eq!(event.mass_b.to_bits(), 4.0f64.to_bits());
    assert_eq!(event.t.to_bits(), 0.001f64.to_bits());
    assert_books(&sim, &event);
    assert_eq!(bits(event.residual), bits(Vec3::ZERO));
    assert_eq!(bits(event.momentum_a_before), bits(event.momentum_a_after));
    assert_eq!(bits(event.momentum_b_before), bits(event.momentum_b_after));
    assert_eq!(sim.total_energy().to_bits(), 0.0f64.to_bits());
    for (v, was) in sim.vel.iter().zip(&vel) {
        assert_eq!(bits(*v), bits(*was));
    }
    assert!(sim.broken[..4].iter().all(|b| *b));
    assert!(sim.broken[4..].iter().all(|b| !*b));
    assert_eq!(sim.apply_halves(2, 0.001), 0);
    assert_eq!(sim.splits.len(), 1);

    for id in [0, 2, 4, 6] {
        sim.vel[id].x = -1.0;
    }
    for id in [1, 3, 5, 7] {
        sim.vel[id].x = 1.0;
    }
    for _ in 0..5 {
        sim.advance();
    }
    for id in [0, 2, 4, 6] {
        assert_eq!(sim.vel[id].x.to_bits(), (-1.0f64).to_bits());
    }
    for id in [1, 3, 5, 7] {
        assert_eq!(sim.vel[id].x.to_bits(), 1.0f64.to_bits());
    }
    assert_eq!(sim.splits.len(), 1);
}

#[test]
fn a_section_at_its_strength_does_not_open_and_neither_does_a_body_with_no_seam() {
    let held = chassis(
        "stiffness 100 damping 0",
        box_beams(),
        "seam pull through 0.5 2 0 normal 1 0 0 strength 200",
    );
    let mut sim = load(&held);
    stretch_front(&mut sim);
    let energy = sim.total_energy();
    assert_eq!(sim.apply_halves(1, 0.001), 0);
    assert!(sim.splits.is_empty());
    assert!(sim.broken.iter().all(|b| !*b));
    assert_eq!(sim.total_energy().to_bits(), energy.to_bits());

    let bare_text = format!(
        "bsn 1\nmaterial m stiffness 100 damping 0 fail_force 40\n\
node 0 0 2 -1 mass 1\nnode 1 1 2 -1 mass 1\n\
node 2 0 3 -1 mass 1\nnode 3 1 3 -1 mass 1\n\
node 4 0 2 1 mass 1\nnode 5 1 2 1 mass 1\n\
node 6 0 3 1 mass 1\nnode 7 1 3 1 mass 1\n\
{}",
        box_beams()
    );
    let mut bare = load(&bare_text);
    stretch_front(&mut bare);
    assert_eq!(bare.apply_force_fracture(1, 0.001), 4);
    assert_eq!(bare.apply_halves(1, 0.001), 0);
    assert!(bare.splits.is_empty());
}

#[test]
fn welds_across_the_cut_tear_together_and_are_not_broken_beams() {
    let text = chassis(
        "stiffness 100 damping 0",
        "beam 0 4 m\nbeam 1 5 m\nbeam 2 6 m\nbeam 3 7 m\n\
beam 0 2 m\nbeam 1 3 m\nbeam 4 6 m\nbeam 5 7 m\n\
weld 0 1 strength 100000 stiffness 100\n\
weld 2 3 strength 100000 stiffness 100\n\
weld 4 5 strength 100000 stiffness 100\n\
weld 6 7 strength 100000 stiffness 100\n",
        "seam pull through 0.5 2 0 normal 1 0 0 strength 150",
    );
    let mut sim = load(&text);
    stretch_front(&mut sim);
    assert_eq!(sim.total_energy().to_bits(), 50.0f64.to_bits());
    assert_eq!(
        sim.apply_weld_tears(1, 0.001),
        0,
        "each weld is under its own strength"
    );
    assert_eq!(sim.apply_halves(1, 0.001), 1);
    assert!(sim.welds.iter().all(|w| w.torn));
    assert_eq!(sim.sample().broken_beams, 0);
    assert_eq!(sim.splits[0].members, 4);
    assert_eq!(sim.splits[0].amount.to_bits(), 200.0f64.to_bits());
    assert_eq!(sim.total_energy().to_bits(), 0.0f64.to_bits());
    assert_books(&sim, &sim.splits[0].clone());
    assert_eq!(bits(sim.splits[0].residual), bits(Vec3::ZERO));
}

#[test]
fn force_fracture_of_every_crossing_member_is_recorded_as_a_half() {
    let text = chassis(
        "stiffness 100 damping 0 fail_force 40",
        box_beams(),
        "seam pull through 0.5 2 0 normal 1 0 0 strength 10000",
    );
    let mut sim = load(&text);
    stretch_front(&mut sim);
    let vel = sim.vel.clone();
    assert_eq!(sim.apply_force_fracture(1, 0.001), 4);
    assert_eq!(sim.apply_halves(1, 0.001), 1);
    assert_eq!(sim.fractures.len(), 4);
    assert_eq!(sim.splits[0].mode, crash_sim::format::SeamMode::Pull);
    assert_eq!(sim.splits[0].amount.to_bits(), 0.0f64.to_bits());
    assert_eq!(sim.splits[0].members, 4);
    assert_books(&sim, &sim.splits[0].clone());
    assert_eq!(bits(sim.splits[0].residual), bits(Vec3::ZERO));
    for (v, was) in sim.vel.iter().zip(&vel) {
        assert_eq!(bits(*v), bits(*was));
    }
    assert!(sim.broken[4..].iter().all(|b| !*b));
}

#[test]
fn one_live_member_keeps_the_body_in_one_piece() {
    let text = chassis(
        "stiffness 100 damping 0 fail_force 40",
        box_beams(),
        "seam pull through 0.5 2 0 normal 1 0 0 strength 10000",
    );
    let mut sim = load(&text);
    sim.pos[1].x = 1.5;
    assert_eq!(sim.apply_force_fracture(1, 0.001), 1);
    assert_eq!(sim.apply_halves(1, 0.001), 0);
    assert!(sim.splits.is_empty());
    assert!(!sim.broken[1] && !sim.broken[2] && !sim.broken[3]);
}

#[test]
fn a_side_impact_spends_its_energy_and_leaves_the_tangential_speed() {
    let open = |energy: f64| {
        let text = chassis(
            "stiffness 100 damping 0",
            box_beams(),
            &format!("seam side through 0 2 0 normal 0 0 1 energy {energy}"),
        );
        let mut sim = load(&text);
        for (id, v) in sim.vel.iter_mut().enumerate().take(8) {
            v.z = if id < 4 { 2.0 } else { -2.0 };
            if id < 4 {
                v.x = 4.0;
            }
        }
        sim
    };
    let mut sim = open(12.0);
    assert_eq!(sim.total_energy().to_bits(), 48.0f64.to_bits());
    assert_eq!(sim.apply_halves(1, 0.001), 1);
    let event = sim.splits[0].clone();
    assert_eq!(event.mode, crash_sim::format::SeamMode::Side);
    assert_eq!(event.amount.to_bits(), 12.0f64.to_bits());
    assert_eq!(event.members, 4);
    assert_eq!(event.mass_a.to_bits(), 4.0f64.to_bits());
    assert_eq!(event.mass_b.to_bits(), 4.0f64.to_bits());
    assert_books(&sim, &event);
    assert_eq!(bits(event.residual), bits(Vec3::ZERO));
    assert_eq!(sim.total_energy().to_bits(), 36.0f64.to_bits());
    for v in sim.vel.iter().take(4) {
        assert_eq!(v.z.to_bits(), 1.0f64.to_bits());
        assert_eq!(v.x.to_bits(), 4.0f64.to_bits());
    }
    for v in sim.vel.iter().take(8).skip(4) {
        assert_eq!(v.z.to_bits(), (-1.0f64).to_bits());
        assert_eq!(v.x.to_bits(), 0.0f64.to_bits());
    }
    assert!(sim.broken[4..8].iter().all(|b| *b));
    assert!(sim.broken[..4].iter().all(|b| !*b));
    assert!(sim.broken[8..].iter().all(|b| !*b));

    let mut stopped = open(16.0);
    assert_eq!(stopped.apply_halves(1, 0.001), 1);
    assert_eq!(stopped.total_energy().to_bits(), 32.0f64.to_bits());
    for v in stopped.vel.iter().take(8) {
        assert_eq!(v.z.to_bits(), 0.0f64.to_bits());
    }
    assert_eq!(bits(stopped.splits[0].residual), bits(Vec3::ZERO));

    let mut poor = open(20.0);
    let vel = poor.vel.clone();
    let energy = poor.total_energy();
    assert_eq!(poor.apply_halves(1, 0.001), 0);
    assert!(poor.splits.is_empty());
    assert!(poor.broken.iter().all(|b| !*b));
    assert_eq!(poor.total_energy().to_bits(), energy.to_bits());
    for (v, was) in poor.vel.iter().zip(&vel) {
        assert_eq!(bits(*v), bits(*was));
    }

    let mut apart = open(12.0);
    for v in &mut apart.vel {
        v.z = 2.0;
    }
    assert_eq!(apart.apply_halves(1, 0.001), 0);
    assert!(apart.splits.is_empty());
}

#[test]
fn a_pole_cuts_the_cabin_in_half_and_a_miss_or_a_live_weld_does_not() {
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\n\
node 0 0 2 -1 mass 1\nnode 1 1 2 -1 mass 1\n\
node 2 0.5 2 -1 mass 1\nnode 3 0.5 3 -1 mass 1\n\
node 4 0 2 1 mass 1\nnode 5 1 2 1 mass 1\n\
node 6 0.5 2 1 mass 1\nnode 7 0.5 3 1 mass 1\n\
beam 2 6 m\nbeam 3 7 m\n\
beam 0 1 m\nbeam 0 2 m\nbeam 1 2 m\nbeam 2 3 m\n\
beam 4 5 m\nbeam 4 6 m\nbeam 5 6 m\nbeam 6 7 m\n\
seam pole 0.5 0 0 0.5 4 0 radius 0.1 energy 3 through 0.5 2 0 normal 0 0 1\n";
    let mut cut = load(text);
    for id in [2, 3, 6, 7] {
        cut.vel[id].z = 2.0;
    }
    assert_eq!(cut.total_energy().to_bits(), 8.0f64.to_bits());
    assert_eq!(cut.apply_halves(1, 0.001), 1);
    let event = cut.splits[0].clone();
    assert_eq!(event.mode, crash_sim::format::SeamMode::Pole);
    assert_eq!(event.amount.to_bits(), 6.0f64.to_bits());
    assert_eq!(event.members, 2);
    assert_eq!(event.mass_a.to_bits(), 4.0f64.to_bits());
    assert_eq!(event.mass_b.to_bits(), 4.0f64.to_bits());
    assert_books(&cut, &event);
    assert_eq!(event.residual.x.to_bits(), 0.0f64.to_bits());
    assert_eq!(event.residual.y.to_bits(), 0.0f64.to_bits());
    assert_eq!(event.residual.z.to_bits(), 4.0f64.to_bits());
    assert_eq!(cut.total_energy().to_bits(), 2.0f64.to_bits());
    for id in [2, 3, 6, 7] {
        assert_eq!(cut.vel[id].z.to_bits(), 1.0f64.to_bits());
    }
    for id in [0, 1, 4, 5] {
        assert_eq!(cut.vel[id].z.to_bits(), 0.0f64.to_bits());
    }
    assert!(cut.broken[0] && cut.broken[1]);
    assert!(cut.broken[2..].iter().all(|b| !*b));

    let again = {
        let mut other = load(text);
        for id in [2, 3, 6, 7] {
            other.vel[id].z = 2.0;
        }
        other.apply_halves(1, 0.001);
        other
    };
    assert_eq!(cut.splits, again.splits);
    for i in 0..cut.pos.len() {
        assert_eq!(bits(cut.vel[i]), bits(again.vel[i]));
    }

    let mut miss = load(text);
    miss.pos[3].y = 6.0;
    miss.pos[7].y = 6.0;
    for id in [2, 3, 6, 7] {
        miss.vel[id].z = 2.0;
    }
    assert_eq!(miss.apply_halves(1, 0.001), 0);
    assert!(miss.splits.is_empty());
    assert!(miss.broken[0]);
    assert!(!miss.broken[1]);
    assert_eq!(miss.vel[3].z.to_bits(), 2.0f64.to_bits());
    assert_eq!(miss.vel[2].z.to_bits(), 1.0f64.to_bits());

    let welded = text.replace(
        "seam pole",
        "weld 2 6 strength 1000000 stiffness 100\nseam pole",
    );
    let mut welded = load(&welded);
    for id in [2, 3, 6, 7] {
        welded.vel[id].z = 2.0;
    }
    assert_eq!(welded.apply_halves(1, 0.001), 0);
    assert!(welded.splits.is_empty());
    assert!(!welded.welds[0].torn);
    assert!(welded.broken[0] && welded.broken[1]);
}

#[test]
fn a_pole_keeps_its_payment_until_the_crossing_weld_tears() {
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\n\
node 0 0 2 -1 mass 1\nnode 1 1 2 -1 mass 1\n\
node 2 0.5 2 -1 mass 1\nnode 3 0.5 3 -1 mass 1\n\
node 4 0 2 1 mass 1\nnode 5 1 2 1 mass 1\n\
node 6 0.5 2 1 mass 1\nnode 7 0.5 3 1 mass 1\n\
beam 2 6 m\nbeam 3 7 m\n\
beam 0 1 m\nbeam 0 2 m\nbeam 1 2 m\nbeam 2 3 m\n\
beam 4 5 m\nbeam 4 6 m\nbeam 5 6 m\nbeam 6 7 m\n\
weld 2 6 strength 1000000 stiffness 100\n\
seam pole 0.5 0 0 0.5 4 0 radius 0.1 energy 3 through 0.5 2 0 normal 0 0 1\n";
    let mut sim = load(text);
    for id in [2, 3, 6, 7] {
        sim.vel[id].z = 2.0;
    }
    let momentum_before = total_momentum(&sim);
    assert_eq!(sim.total_energy().to_bits(), 8.0f64.to_bits());
    assert_eq!(momentum_before.z.to_bits(), 8.0f64.to_bits());
    assert_eq!(sim.apply_halves(1, 0.001), 0);
    assert!(sim.splits.is_empty());
    assert!(sim.broken[0] && sim.broken[1]);
    assert!(!sim.welds[0].torn);
    assert_eq!(sim.total_energy().to_bits(), 2.0f64.to_bits());
    let after_cut = total_momentum(&sim);
    assert_eq!(after_cut.z.to_bits(), 4.0f64.to_bits());
    assert_eq!(
        (momentum_before.z - after_cut.z).to_bits(),
        4.0f64.to_bits()
    );
    // A second pass still has no half: the weld is live, and the beams stay cut.
    assert_eq!(sim.apply_halves(2, 0.001), 0);
    assert!(sim.splits.is_empty());
    for id in [2, 3, 6, 7] {
        assert_eq!(sim.vel[id].z.to_bits(), 1.0f64.to_bits());
    }
    sim.welds[0].torn = true;
    assert_eq!(sim.apply_halves(3, 0.001), 1);
    let event = sim.splits[0].clone();
    assert_eq!(event.mode, SeamMode::Pole);
    assert_eq!(event.amount.to_bits(), 6.0f64.to_bits());
    assert_eq!(event.members, 3);
    assert_eq!(event.residual.x.to_bits(), 0.0f64.to_bits());
    assert_eq!(event.residual.y.to_bits(), 0.0f64.to_bits());
    assert_eq!(event.residual.z.to_bits(), 4.0f64.to_bits());
    assert_books(&sim, &event);
    assert_eq!(
        bits(event.momentum_a_before + event.momentum_b_before),
        bits(momentum_before)
    );
    assert_eq!(
        bits(event.momentum_a_after + event.momentum_b_after),
        bits(after_cut)
    );
    assert_eq!(sim.total_energy().to_bits(), 2.0f64.to_bits());
    for id in [2, 3, 6, 7] {
        assert_eq!(sim.vel[id].z.to_bits(), 1.0f64.to_bits());
    }
    assert_eq!(sim.apply_halves(4, 0.001), 0);
    assert_eq!(sim.splits.len(), 1);
}

#[test]
fn a_rolled_body_tears_along_the_beltline_and_an_upright_one_does_not() {
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\n\
node 0 0 2 0 mass 1\nnode 1 1 2 0 mass 1\n\
node 2 0 3 0 mass 1\nnode 3 1 3 0 mass 1\n\
beam 0 1 m\nbeam 2 3 m\nbeam 0 2 m\nbeam 1 3 m\n\
seam roll through 0.5 2.5 0 normal 0 1 0 strength 80\n";
    let mut upright = load(text);
    upright.pos[2].y = 4.0;
    upright.pos[3].y = 4.0;
    let energy = upright.total_energy();
    assert_eq!(energy.to_bits(), 100.0f64.to_bits());
    assert_eq!(upright.apply_halves(1, 0.001), 0);
    assert!(upright.splits.is_empty());
    assert!(upright.broken.iter().all(|b| !*b));
    assert_eq!(upright.total_energy().to_bits(), energy.to_bits());

    let mut rolled = load(text);
    rolled.pos[0] = Vec3::new(0.0, 2.0, -1.0);
    rolled.pos[1] = Vec3::new(1.0, 2.0, -1.0);
    rolled.pos[2] = Vec3::new(0.0, 2.0, 1.0);
    rolled.pos[3] = Vec3::new(1.0, 2.0, 1.0);
    let vel = rolled.vel.clone();
    assert_eq!(rolled.total_energy().to_bits(), 100.0f64.to_bits());
    assert_eq!(rolled.apply_halves(1, 0.001), 1);
    let event = rolled.splits[0].clone();
    assert_eq!(event.mode, crash_sim::format::SeamMode::Roll);
    assert_eq!(event.amount.to_bits(), 200.0f64.to_bits());
    assert_eq!(event.members, 2);
    assert_eq!(event.mass_a.to_bits(), 2.0f64.to_bits());
    assert_eq!(event.mass_b.to_bits(), 2.0f64.to_bits());
    assert_books(&rolled, &event);
    assert_eq!(bits(event.residual), bits(Vec3::ZERO));
    assert_eq!(rolled.total_energy().to_bits(), 0.0f64.to_bits());
    for (v, was) in rolled.vel.iter().zip(&vel) {
        assert_eq!(bits(*v), bits(*was));
    }
    assert!(rolled.broken[2] && rolled.broken[3]);
    assert!(!rolled.broken[0] && !rolled.broken[1]);
}

#[test]
fn two_advances_of_a_pull_match_bit_for_bit() {
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\n\
node 0 0 2 -1 mass 1\nnode 1 1.5 2 -1 mass 1\n\
node 2 0 3 -1 mass 1\nnode 3 1.5 3 -1 mass 1\n\
node 4 0 2 1 mass 1\nnode 5 1.5 2 1 mass 1\n\
node 6 0 3 1 mass 1\nnode 7 1.5 3 1 mass 1\n\
beam 0 1 m rest 1\nbeam 2 3 m rest 1\nbeam 4 5 m rest 1\nbeam 6 7 m rest 1\n\
beam 0 4 m\nbeam 1 5 m\nbeam 2 6 m\nbeam 3 7 m\n\
beam 0 2 m\nbeam 1 3 m\nbeam 4 6 m\nbeam 5 7 m\n\
seam pull through 0.5 2 0 normal 1 0 0 strength 150\n";
    let run = || {
        let mut sim = load(text);
        sim.advance();
        sim
    };
    let a = run();
    let b = run();
    assert_eq!(a.splits.len(), 1);
    assert_eq!(a.splits, b.splits);
    assert_books(&a, &a.splits[0]);
    assert_eq!(a.splits[0].mode, SeamMode::Pull);
    for i in 0..a.pos.len() {
        assert_eq!(bits(a.pos[i]), bits(b.pos[i]));
        assert_eq!(bits(a.vel[i]), bits(b.vel[i]));
    }
    assert_eq!(a.broken, b.broken);
}

#[test]
fn the_default_cube_and_the_shipped_bodies_do_not_open() {
    let mut cube = Sim::new(cfg());
    cube.advance();
    assert!(cube.splits.is_empty());

    for name in [
        "cube.bsn",
        "box.bsn",
        "car_basic.bsn",
        "validation_car.bsn",
        "validation_wall.bsn",
        "validation_wall_m5.bsn",
    ] {
        let path = format!("{}/scenarios/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        let body = parse(&text).unwrap();
        assert!(body.seams.is_empty(), "{name}");
    }
}

#[test]
fn split_event_text_is_stable() {
    let text = split_events_text(&[SplitEvent {
        t: 0.001,
        mode: SeamMode::Side,
        mass_a: 4.0,
        mass_b: 4.0,
        momentum_a_before: Vec3::ZERO,
        momentum_b_before: Vec3::ZERO,
        momentum_a_after: Vec3::ZERO,
        momentum_b_after: Vec3::ZERO,
        residual: Vec3::new(0.0, 0.0, 0.0),
        amount: 12.0,
        members: 4,
    }]);
    assert_eq!(
        text,
        "split t=0.0010 mode=side mass_a=4.000000 mass_b=4.000000 members=4 amount=12.000000 residual=0.000000 0.000000 0.000000\n"
    );
}

#[test]
fn events_flag_prints_a_split_line() {
    let path = std::env::temp_dir().join(format!("crash-sim-halve-{}.bsn", std::process::id()));
    let text = "bsn 4\nmaterial m stiffness 100 damping 0\n\
node 0 0 2 -1 mass 1\nnode 1 1.5 2 -1 mass 1\n\
node 2 0 3 -1 mass 1\nnode 3 1.5 3 -1 mass 1\n\
node 4 0 2 1 mass 1\nnode 5 1.5 2 1 mass 1\n\
node 6 0 3 1 mass 1\nnode 7 1.5 3 1 mass 1\n\
beam 0 1 m rest 1\nbeam 2 3 m rest 1\nbeam 4 5 m rest 1\nbeam 6 7 m rest 1\n\
beam 0 4 m\nbeam 1 5 m\nbeam 2 6 m\nbeam 3 7 m\n\
seam pull through 0.5 2 0 normal 1 0 0 strength 150\n";
    std::fs::write(&path, text).unwrap();
    let bin = env!("CARGO_BIN_EXE_crash-sim");
    let out = Command::new(bin)
        .args([
            "--body",
            path.to_str().unwrap(),
            "--duration",
            "0.002",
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
    let _ = std::fs::remove_file(&path);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed = String::from_utf8(out.stdout).unwrap();
    assert!(
        printed.contains("split t=") && printed.contains("mode=pull"),
        "{printed}"
    );
}
