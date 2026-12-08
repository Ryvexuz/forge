//! Interior 3D Voronoi: volume, mass, centre, inertia, and a refused multi-car substep.
//! The wall is not a crash-test fit. Accent 7504 was not used. Rio 7751 was not read.

use crash_sim::car_contact::ContactSettings;
use crash_sim::format::parse;
use crash_sim::multi_car::{CarControls, CarPlacement, MultiError, MultiSim};
use crash_sim::vec3::Vec3;
use crash_sim::{Config, Sim};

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

fn wall() -> String {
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
group wall 0 1 2 3 4 5 6 7\n\
voronoi wall seeds 4\n"
        .to_string()
}

fn shattered() -> Sim {
    let mut sim = Sim::from_body(cfg(), &parse(&wall()).unwrap()).unwrap();
    sim.pos[2].y = 1.8;
    sim.advance();
    sim
}

#[test]
fn sim_fragments_sum_to_the_group_mass_and_match_across_runs() {
    let a = shattered();
    let b = shattered();
    assert!(a.check().is_ok(), "{:?}", a.check());
    let fa = a.debris_fragments();
    let fb = b.debris_fragments();
    assert_eq!(fa.len(), 4);
    let mass: f64 = fa.iter().map(|c| c.mass).sum();
    assert!((mass - 8.0).abs() < 1e-9, "mass {mass}");
    let volume: f64 = fa.iter().map(|c| c.volume).sum();
    assert!(volume.is_finite() && volume > 0.0, "volume {volume}");
    let mut com = Vec3::ZERO;
    for cell in &fa {
        assert!(cell.volume > 0.0, "empty cell");
        assert!(cell.inertia[0] > 0.0 && cell.inertia[1] > 0.0 && cell.inertia[2] > 0.0);
        assert!(cell.inertia.iter().all(|v| v.is_finite()));
        com += cell.center * cell.mass;
    }
    com = com * (1.0 / mass);
    let mut lo = a.pos[0];
    let mut hi = a.pos[0];
    for p in &a.pos {
        lo.x = lo.x.min(p.x);
        lo.y = lo.y.min(p.y);
        lo.z = lo.z.min(p.z);
        hi.x = hi.x.max(p.x);
        hi.y = hi.y.max(p.y);
        hi.z = hi.z.max(p.z);
    }
    assert!(com.x > lo.x && com.x < hi.x, "com x {}", com.x);
    assert!(com.y > lo.y && com.y < hi.y, "com y {}", com.y);
    assert!(com.z > lo.z && com.z < hi.z, "com z {}", com.z);
    assert_eq!(fa.len(), fb.len());
    for (c, d) in fa.iter().zip(&fb) {
        assert_eq!(c.mass.to_bits(), d.mass.to_bits());
        assert_eq!(c.volume.to_bits(), d.volume.to_bits());
        assert_eq!(c.center.x.to_bits(), d.center.x.to_bits());
        assert_eq!(c.center.y.to_bits(), d.center.y.to_bits());
        assert_eq!(c.center.z.to_bits(), d.center.z.to_bits());
        for k in 0..6 {
            assert_eq!(c.inertia[k].to_bits(), d.inertia[k].to_bits());
        }
    }
}

#[test]
fn a_flat_group_is_refused_without_panicking() {
    let text = "bsn 4\n\
material m stiffness 10 damping 0 fail_force 1\n\
node 0 0 1 0 mass 1\n\
node 1 1 1 0 mass 1\n\
node 2 0 1 1 mass 1\n\
node 3 1 1 1 mass 1\n\
beam 0 1 m rest 0.2\n\
beam 0 2 m\n\
beam 1 3 m\n\
beam 2 3 m\n\
group sheet 0 1 2 3\n\
voronoi sheet seeds 3\n";
    let mut sim = Sim::from_body(cfg(), &parse(text).unwrap()).unwrap();
    sim.advance();
    let err = sim.check().unwrap_err();
    assert!(
        err.contains("no volume") || err.contains("clipped to nothing"),
        "{err}"
    );
    assert!(sim.shatter().is_none());
    assert!(sim.debris_fragments().is_empty());
}

fn car_text() -> String {
    "bsn 4\n\
material weak stiffness 100 damping 0 fail_force 20\n\
material soft stiffness 1 damping 0\n\
node 0 0 1 0 mass 1\n\
node 1 0.2 1 0 mass 1\n\
node 2 0 1.4 0 mass 1\n\
node 3 0.2 1.4 0 mass 1\n\
node 4 0 1 0.4 mass 1\n\
node 5 0.2 1 0.4 mass 1\n\
node 6 0 1.4 0.4 mass 1\n\
node 7 0.2 1.4 0.4 mass 1\n\
node 8 0 2 1 mass 1\n\
node 9 2 2 1 mass 1\n\
beam 0 1 weak\n\
beam 0 2 weak\n\
beam 0 4 weak\n\
beam 1 3 weak\n\
beam 1 5 weak\n\
beam 2 3 weak\n\
beam 2 6 weak\n\
beam 3 7 weak\n\
beam 4 5 weak\n\
beam 4 6 weak\n\
beam 5 7 weak\n\
beam 6 7 weak\n\
beam 8 9 soft rest 1\n\
group wall 0 1 2 3 4 5 6 7\n\
voronoi wall seeds 4\n\
wheel w mount 8 radius 0.2 width 0.1 mass 5 inertia 0.1 steerable yes driven yes braked yes\n\
suspension w spring 100 damper 10 rest 0.5 travel 0.2 0.8\n\
tyre w mu 1 radial_stiffness 1000 radial_damping 10 long_stiffness 5 lat_stiffness 5\n\
controls max_steer_deg 20 max_drive_torque 10 max_brake_torque 10\n"
        .to_string()
}

fn stretched_car() -> Sim {
    let mut sim = Sim::from_car(cfg(), &parse(&car_text()).unwrap()).unwrap();
    sim.pos[2].y = 1.8;
    sim
}

fn bits(v: Vec3) -> [u64; 3] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

#[test]
fn a_refused_multi_car_substep_puts_the_shatter_back() {
    let mut alone = stretched_car();
    alone.advance();
    assert!(alone.shatter().is_some(), "the lone car did not shatter");
    assert!(
        alone.check().is_err(),
        "the witness beam should fail the check"
    );

    let h = cfg().dt;
    let settings = ContactSettings::new(0.125, 0.0, h, 0.125 / 8.0, 0.125 / 2.0).unwrap();
    let mut multi = MultiSim::new(
        vec![stretched_car(), stretched_car()],
        &[
            CarPlacement { offset: Vec3::ZERO },
            CarPlacement {
                offset: Vec3::new(30.0, 0.0, 0.0),
            },
        ],
        settings,
        h,
    )
    .unwrap();
    let pose: Vec<Vec<Vec3>> = (0..2).map(|i| multi.sim(i).pos.to_vec()).collect();
    let vel: Vec<Vec<Vec3>> = (0..2).map(|i| multi.sim(i).vel.to_vec()).collect();
    let wheels: Vec<Vec<(Vec3, Vec3)>> = (0..2)
        .map(|i| {
            multi
                .sim(i)
                .car
                .as_ref()
                .unwrap()
                .wheels
                .iter()
                .map(|w| (w.pos, w.vel))
                .collect()
        })
        .collect();
    let err = multi.advance_on_sweep(
        &[CarControls {
            throttle: 0.0,
            brake: 0.0,
            steer: 0.0,
        }; 2],
    );
    assert!(
        matches!(err, Err(MultiError::Unstable { car: 0, .. })),
        "{err:?}"
    );
    for i in 0..2 {
        assert!(
            multi.sim(i).shatter().is_none(),
            "car {i} kept a rolled-back shatter"
        );
        assert!(multi.sim(i).debris_chunks().is_empty());
        assert!(multi.sim(i).debris_fragments().is_empty());
        for (got, exp) in multi.sim(i).pos.iter().zip(&pose[i]) {
            assert_eq!(bits(*got), bits(*exp));
        }
        for (got, exp) in multi.sim(i).vel.iter().zip(&vel[i]) {
            assert_eq!(bits(*got), bits(*exp));
        }
        for (got, exp) in multi
            .sim(i)
            .car
            .as_ref()
            .unwrap()
            .wheels
            .iter()
            .zip(&wheels[i])
        {
            assert_eq!(bits(got.pos), bits(exp.0));
            assert_eq!(bits(got.vel), bits(exp.1));
        }
    }
}
