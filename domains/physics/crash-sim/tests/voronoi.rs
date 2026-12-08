//! Opt-in Voronoi debris. The wall is not a crash-test fit. Accent and Rio are not read.

use crash_sim::format::{parse, write};
use crash_sim::{Config, Sim};

fn wall(voronoi: bool) -> String {
    let mut s = String::from(
        "bsn 4\n\
material m stiffness 100 damping 0 fail_force 20\n\
node 0 0 1 0 mass 1\n\
node 1 0.05 1 0 mass 1\n\
node 2 0 1.4 0 mass 1\n\
node 3 0.05 1.4 0 mass 1\n\
node 4 0 1 0.4 mass 1\n\
node 5 0.05 1 0.4 mass 1\n\
node 6 0 1.4 0.4 mass 1\n\
node 7 0.05 1.4 0.4 mass 1\n\
beam 0 1 m\n\
beam 0 2 m\n\
beam 0 4 m\n\
beam 1 3 m\n\
beam 1 5 m\n\
beam 2 3 m\n\
beam 2 6 m\n\
beam 3 7 m\n\
beam 4 5 m\n\
beam 4 6 m\n\
beam 5 7 m\n\
beam 6 7 m\n\
group wall 0 1 2 3 4 5 6 7\n",
    );
    if voronoi {
        s.push_str("voronoi wall seeds 4\n");
    }
    s
}

fn cfg() -> Config {
    Config {
        duration: 1.0,
        dt: 0.01,
        substeps: 1,
        gravity: 9.81,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    }
}

fn stretched(text: &str) -> Sim {
    let mut sim = Sim::from_body(cfg(), &parse(text).unwrap()).unwrap();
    sim.pos[2].y = 1.8;
    sim
}

#[test]
fn a_fracture_hands_the_wall_to_chunks_that_come_down() {
    let mut a = stretched(&wall(true));
    let mut b = stretched(&wall(true));
    a.advance();
    b.advance();
    assert!(a.check().is_ok(), "{:?}", a.check());
    let (t, chunks, mass) = a.shatter().expect("shattered");
    assert_eq!(chunks, 4);
    assert!((mass - 8.0).abs() < 1.0e-9, "mass {mass}");
    assert!(t > 0.0);
    let chunks_a = a.debris_chunks();
    let chunks_b = b.debris_chunks();
    assert_eq!(chunks_a.len(), 4);
    let mass_sum: f64 = chunks_a.iter().map(|c| c.mass).sum();
    assert!((mass_sum - 8.0).abs() < 1.0e-6, "chunk mass {mass_sum}");
    for (c, d) in chunks_a.iter().zip(&chunks_b) {
        assert_eq!(c.position.x.to_bits(), d.position.x.to_bits());
        assert_eq!(c.position.y.to_bits(), d.position.y.to_bits());
        assert_eq!(c.position.z.to_bits(), d.position.z.to_bits());
        assert_eq!(c.velocity.y.to_bits(), d.velocity.y.to_bits());
    }
    let frozen: Vec<_> = a.pos.clone();
    for _ in 0..200 {
        a.advance();
    }
    assert!(a.check().is_ok(), "{:?}", a.check());
    for i in 0..8 {
        assert_eq!(
            a.pos[i].x.to_bits(),
            frozen[i].x.to_bits(),
            "node {i} moved"
        );
        assert_eq!(
            a.pos[i].y.to_bits(),
            frozen[i].y.to_bits(),
            "node {i} moved"
        );
        assert_eq!(
            a.pos[i].z.to_bits(),
            frozen[i].z.to_bits(),
            "node {i} moved"
        );
    }
    let down = a.debris_chunks();
    assert_eq!(down.len(), 4);
    for c in &down {
        assert!(c.position.y < 0.45, "chunk still up at {}", c.position.y);
        assert!(
            c.position.y > -0.05,
            "chunk through the floor at {}",
            c.position.y
        );
        let speed = (c.velocity.x * c.velocity.x
            + c.velocity.y * c.velocity.y
            + c.velocity.z * c.velocity.z)
            .sqrt();
        assert!(speed < 1.5, "chunk still fast at {speed}");
    }
}

#[test]
fn without_the_line_there_is_no_debris() {
    let mut sim = stretched(&wall(false));
    sim.advance();
    assert!(sim.shatter().is_none());
    assert!(sim.debris_chunks().is_empty());
    assert!(sim.broken.iter().any(|b| *b) || !sim.fractures.is_empty());
    let accent = std::fs::read_to_string("scenarios/validation_wall.bsn").unwrap();
    let rio = std::fs::read_to_string("scenarios/validation_wall_b.bsn").unwrap();
    assert!(!accent.contains("voronoi"));
    assert!(!rio.contains("voronoi"));
}

#[test]
fn a_weld_into_the_group_is_torn_and_stops_pulling() {
    let mut text = wall(true);
    text = text.replace("beam 0 1 m\n", "node 8 3 2 3 mass 1\nbeam 0 1 m\n");
    text = text.replace(
        "group wall",
        "weld 8 0 strength 50 stiffness 1000\ngroup wall",
    );
    let mut sim = stretched(&text);
    sim.advance();
    assert!(sim.welds[0].torn, "the weld into the group is still live");
    let h = sim.cfg.dt;
    let g = sim.cfg.gravity;
    let v = sim.vel[8];
    let p = sim.pos[8];
    // Torn weld, no beam on this node: the next substep is gravity only.
    let expected_v = crash_sim::vec3::Vec3::new(v.x, v.y - g * h, v.z);
    let expected_p = crash_sim::vec3::Vec3::new(
        p.x + expected_v.x * h,
        p.y + expected_v.y * h,
        p.z + expected_v.z * h,
    );
    sim.advance();
    assert_eq!(sim.pos[8].x.to_bits(), expected_p.x.to_bits());
    assert_eq!(sim.pos[8].y.to_bits(), expected_p.y.to_bits());
    assert_eq!(sim.pos[8].z.to_bits(), expected_p.z.to_bits());
    assert_eq!(sim.vel[8].x.to_bits(), expected_v.x.to_bits());
    assert_eq!(sim.vel[8].y.to_bits(), expected_v.y.to_bits());
    assert_eq!(sim.vel[8].z.to_bits(), expected_v.z.to_bits());
}

#[test]
fn a_direct_seed_count_outside_the_parser_is_refused() {
    let mut body = parse(&wall(true)).unwrap();
    body.voronoi.as_mut().unwrap().seeds = 0;
    let err = match Sim::from_body(cfg(), &body) {
        Err(err) => err,
        Ok(_) => panic!("seeds 0 was accepted"),
    };
    assert!(err.contains("seeds 0"), "{err}");
    body.voronoi.as_mut().unwrap().seeds = 10000;
    let err = match Sim::from_body(cfg(), &body) {
        Err(err) => err,
        Ok(_) => panic!("seeds 10000 was accepted"),
    };
    assert!(err.contains("seeds 10000"), "{err}");
}

#[test]
fn voronoi_line_round_trips_and_is_refused_when_it_is_wrong() {
    let text = wall(true);
    let body = parse(&text).unwrap();
    assert_eq!(body.voronoi.as_ref().unwrap().seeds, 4);
    assert_eq!(write(&body), text);

    let old = text.replace("bsn 4\n", "bsn 1\n");
    let err = parse(&old).unwrap_err();
    assert!(err.to_string().contains("needs version 4"), "{err}");

    let bad_seeds = text.replace("seeds 4\n", "seeds 2\n");
    let err = parse(&bad_seeds).unwrap_err();
    assert!(err.to_string().contains("seeds 2"), "{err}");

    let missing = text.replace("voronoi wall", "voronoi nose");
    let err = parse(&missing).unwrap_err();
    assert!(err.to_string().contains("unknown group"), "{err}");
}
