//! Stage 8 pure-Rust section & `.bsn` crash tests (B-rep/STEP/STL/Sketch CAD tests live
//! in `host/desktop-studio` using Forge `domains/cad/{brep-kernel, constraint-sketch}`).

use crash_sim::cad::{plate_crash_bsn, CrashRail, Plate, STEEL_DENSITY};
use crash_sim::format::parse;
use crash_sim::world::{Action, Backend, World};
use crash_sim::Config;

fn near(got: f64, expect: f64, tol: f64) -> bool {
    (got - expect).abs() <= tol
}

fn crush_of(plate: Plate) -> f64 {
    let text = plate_crash_bsn(plate, 5.0, 0.01);
    let body = parse(&text).expect("plate bsn");
    let cfg = Config {
        duration: 0.015,
        dt: 0.001,
        substeps: 10,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let mut world = World::load(cfg, &body, Backend::Legacy, 1).expect("plate loads");
    for _ in 0..15 {
        world.step(Action::coast()).expect("plate stays finite");
    }
    let mut min_x = f64::MAX;
    let mut max_x = f64::MIN;
    for p in &world.sim.pos {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
    }
    let extent = max_x - min_x;
    plate.thickness - extent
}

#[test]
fn the_cad_plate_is_used_in_a_crash_and_thickness_changes_it() {
    let thin = Plate {
        length: 0.40,
        height: 0.12,
        thickness: 0.004,
    };
    let thick = Plate {
        thickness: 0.008,
        ..thin
    };
    assert!(near(thick.mass_kg() / thin.mass_kg(), 2.0, 1.0e-12));
    assert!(near(thin.mass_kg(), thin.volume() * STEEL_DENSITY, 1.0e-12));
    let thin_crush = crush_of(thin);
    let thick_crush = crush_of(thick);
    assert!(thin_crush.is_finite() && thick_crush.is_finite());
    assert!(thin_crush > 0.0 && thick_crush > 0.0);
    assert!(thin_crush < thin.thickness && thick_crush < thick.thickness);
    assert!((thin_crush - thick_crush).abs() > 1.0e-4);
}

fn hand_section() -> (f64, f64, f64) {
    let area_mm2 = 60.0 * 50.0 - 56.4 * 46.4;
    let i_width_mm4 = (60.0 * 50.0_f64.powi(3) - 56.4 * 46.4_f64.powi(3)) / 12.0;
    let i_height_mm4 = (50.0 * 60.0_f64.powi(3) - 46.4 * 56.4_f64.powi(3)) / 12.0;
    (
        area_mm2 * 1.0e-6,
        i_width_mm4 * 1.0e-12,
        i_height_mm4 * 1.0e-12,
    )
}

#[test]
fn the_rail_section_matches_the_hand_calculation() {
    let (area, i_width, i_height) = hand_section();
    assert!(near(area, 383.04e-6, 1.0e-12), "area {area}");
    assert!(near(i_width, 1.554824832e-7, 1.0e-15), "I width {i_width}");

    let rail = CrashRail {
        fillet: 0.0,
        ..CrashRail::front_rail()
    };
    assert!(near(rail.area(), area, 1.0e-12), "{}", rail.area());
    let walls = 2.0 * 0.0018 * (0.060 + 0.050 - 2.0 * 0.0018);
    assert!(near(rail.area(), walls, 1.0e-12), "{walls}");
    assert!(near(rail.second_moment_about_width(), i_width, 1.0e-16));
    assert!(near(rail.second_moment_about_height(), i_height, 1.0e-16));

    let e = 210.0e9;
    let sy = 365.0e6;
    let length = 0.300;
    let k = e * area / length;
    assert!(near(rail.axial_stiffness(), k, 1.0e-6));
    let yield_strain = sy / e;
    assert!(near(rail.yield_strain(), yield_strain, 1.0e-15));
    let squash = sy * area;
    assert!(near(rail.squash_force(), squash, 1.0e-4));
    let force = 4.0 * rail.longeron_stiffness() * rail.yield_strain() * length;
    assert!(near(force, squash, 1.0e-4));

    let m_width = sy * i_width / (0.050 / 2.0);
    let m_height = sy * i_height / (0.060 / 2.0);
    assert!(near(rail.yield_moment_about_width(), m_width, 1.0e-6));
    assert!(near(rail.yield_moment_about_height(), m_height, 1.0e-6));

    let mass = 7850.0 * area * length;
    assert!(near(rail.mass_kg(), mass, 1.0e-9));
}

fn filleted_hand_area_m2() -> f64 {
    let outer = 60.0 * 50.0 - (4.0 - std::f64::consts::PI) * 25.0;
    let inner = 56.4 * 46.4 - (4.0 - std::f64::consts::PI) * 3.2 * 3.2;
    (outer - inner) * 1.0e-6
}

#[test]
fn the_filleted_front_rail_is_the_default_section() {
    let rail = CrashRail::front_rail();
    assert!(near(rail.fillet, 0.005, 0.0));
    let sharp = CrashRail {
        fillet: 0.0,
        ..rail
    };
    let area = filleted_hand_area_m2();
    assert!(near(area, 370.3699075669853e-6, 1.0e-15));
    assert!(near(rail.area(), area, 1.0e-12));
    assert!(rail.area() < sharp.area());
    assert!(rail.second_moment_about_width() < sharp.second_moment_about_width());
    assert!(rail.second_moment_about_height() < sharp.second_moment_about_height());
    let profile = rail.profile().expect("filleted profile");
    assert!(near(profile.outer_arcs[0].radius, 0.005, 1.0e-12));
    assert!(near(profile.inner_arcs[0].radius, 0.0032, 1.0e-12));
    assert!(near(profile.outer_arcs[0].end.x, 0.005, 1.0e-9));
    assert!(near(profile.outer_arcs[0].end.y, 0.0, 1.0e-9));
    let inset = 0.005 * (1.0 - 1.0 / 2.0_f64.sqrt());
    assert!(near(profile.outer[0].x, inset, 1.0e-9) && near(profile.outer[0].y, inset, 1.0e-9));
}

#[test]
fn the_rail_crash_beams_use_the_section_not_a_constant() {
    let rail = CrashRail::front_rail();
    let text = rail.crash_bsn(15.0, 0.005).expect("bsn");
    let body = parse(&text).expect("rail bsn");
    assert_eq!(body.materials.len(), 1);
    assert_eq!(body.beams.len(), 4);
    assert_eq!(body.nodes.len(), 8);
    let mat = &body.materials[0];
    assert!(near(mat.stiffness, rail.longeron_stiffness(), 1.0e-6));
    assert!(near(mat.damping, rail.longeron_damping(), 1.0e-6));
    assert_eq!(mat.yield_strain, Some(rail.yield_strain()));

    let cfg = Config {
        duration: 0.002,
        dt: 0.0001,
        substeps: 10,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let mut world = World::load(cfg, &body, Backend::Legacy, 1).expect("rail loads");
    for _ in 0..20 {
        world.step(Action::coast()).expect("rail stays finite");
    }
    let yielded = world
        .sim
        .beams
        .iter()
        .zip(&world.sim.rest0)
        .any(|(b, rest0)| b.rest < rest0 - 1.0e-6);
    assert!(yielded, "15 m/s did not take a longeron past yield");
}
