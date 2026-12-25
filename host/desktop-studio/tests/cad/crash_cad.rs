//! Host-level CAD/Physics composition tests replacing `truck-*`/`ezpz`/`ruststep`
//! with Forge `domains/cad/{brep-kernel, constraint-sketch}` + `live-link` + `crash-sim`.

use crash_sim::cad::{plate_crash_bsn, CrashRail, Plate, STEEL_DENSITY};
use crash_sim::format::parse;
use crash_sim::world::{Action, Backend, World};
use crash_sim::Config;
use desktop_studio::crash_cad::{
    box_solid, box_stl_bytes, crash_rail_solid, cylinder_solid, plate_solid, solve_rectangle_sketch,
    solid_bounds_m, solid_mass_properties, step_round_trip, step_text,
};

#[test]
fn brep_plate_and_cylinder_solids_match_dimensions() {
    let plate = Plate {
        length: 0.40,
        height: 0.12,
        thickness: 0.004,
    };
    let solid = plate_solid(plate).expect("plate solid");
    let props = solid_mass_properties(&solid).expect("mass props");
    let vol_m3 = props.volume_mm3 * 1e-9;
    assert!(
        (vol_m3 - plate.volume()).abs() / plate.volume() < 1e-6,
        "vol {vol_m3} vs {}",
        plate.volume()
    );
    let _ = box_solid(1.0, 1.0, 1.0).expect("unit box");

    let cyl = cylinder_solid(0.01, 0.05).expect("cylinder");
    let cprops = solid_mass_properties(&cyl).expect("cyl props");
    let cvol_m3 = cprops.volume_mm3 * 1e-9;
    let expected = std::f64::consts::PI * 0.01 * 0.01 * 0.05;
    assert!(
        (cvol_m3 - expected).abs() / expected < 1e-3,
        "cyl {cvol_m3} vs {expected}"
    );
}

#[test]
fn step_and_stl_round_trip_plate_without_truck_or_ruststep() {
    let plate = Plate {
        length: 0.40,
        height: 0.12,
        thickness: 0.004,
    };
    let solid = plate_solid(plate).expect("plate solid");
    let step = step_text(&solid).expect("step export");
    assert!(step.starts_with("ISO-10303-21;"));
    assert!(step.contains("MANIFOLD_SOLID_BREP"));
    let report = step_round_trip(&step).expect("brep-kernel STEP round trip");
    let props = solid_mass_properties(&report.solid).expect("imported props");
    assert!((props.volume_mm3 * 1e-9 - plate.volume()).abs() < 1e-8);

    let stl = box_stl_bytes(plate.thickness, plate.height, plate.length).expect("stl");
    assert!(stl.len() >= 84 + 12 * 50);
    let tri_count = u32::from_le_bytes([stl[80], stl[81], stl[82], stl[83]]);
    assert_eq!(tri_count, 12);
}

#[test]
fn constraint_sketch_and_extruded_crash_rail_compose_with_crash_sim() {
    let solved = solve_rectangle_sketch(0.08, 0.05).expect("sketch solves");
    assert!((solved[2].x - 0.08).abs() < 1e-9);
    assert!((solved[2].y - 0.05).abs() < 1e-9);

    let rail = CrashRail::front_rail();
    let solid = crash_rail_solid(&rail).expect("rail brep");
    let bbox = solid_bounds_m(&solid).expect("rail bbox");
    assert!((bbox.max[0] - bbox.min[0] - 300.0).abs() < 1e-3);

    let bsn = plate_crash_bsn(
        Plate {
            length: 0.40,
            height: 0.12,
            thickness: 0.004,
        },
        5.0,
        0.01,
    );
    const { assert!(STEEL_DENSITY > 7000.0) };
    let body = parse(&bsn).expect("plate bsn");
    let cfg = Config {
        duration: 0.005,
        dt: 0.001,
        substeps: 10,
        gravity: 0.0,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let mut world = World::load(cfg, &body, Backend::Legacy, 1).expect("loads");
    for _ in 0..5 {
        world.step(Action::coast()).expect("finite");
    }
}
