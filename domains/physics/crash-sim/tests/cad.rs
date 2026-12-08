//! Stage 8: a dimension-driven plate and a cylinder, a constrained sketch extruded into a
//! crash rail, exported, then crashed.

use crash_sim::cad::{
    bounds, box_solid, cylinder_solid, mesh_of, plate_crash_bsn, step_text, stl_bytes, CrashRail,
    Plate, Point2, Sketch, STEEL_DENSITY,
};
use crash_sim::format::parse;
use crash_sim::world::{Action, Backend, World};
use crash_sim::Config;
use std::io::Cursor;
use truck_meshalgo::prelude::*;
use truck_polymesh::stl::{self, StlType};

fn extent(mesh: &PolygonMesh) -> (f64, f64, f64) {
    let (min, max) = bounds(mesh);
    (max.x - min.x, max.y - min.y, max.z - min.z)
}

#[test]
fn a_box_and_a_cylinder_match_their_dimensions() {
    let plate = Plate {
        length: 0.40,
        height: 0.12,
        thickness: 0.004,
    };
    let mesh = mesh_of(&plate.solid(), 1.0e-4);
    let (dx, dy, dz) = extent(&mesh);
    assert!((dx - 0.004).abs() < 1.0e-6, "thickness {dx}");
    assert!((dy - 0.12).abs() < 1.0e-6, "height {dy}");
    assert!((dz - 0.40).abs() < 1.0e-6, "length {dz}");
    let vol = mesh.volume();
    assert!(
        (vol - plate.volume()).abs() / plate.volume() < 1.0e-6,
        "mesh volume {vol}, solid {}",
        plate.volume()
    );

    let cyl = cylinder_solid(0.01, 0.05);
    let cmesh = mesh_of(&cyl, 1.0e-4);
    let (cx, cy, cz) = extent(&cmesh);
    assert!((cx - 0.02).abs() < 5.0e-4, "cylinder width {cx}");
    assert!((cy - 0.02).abs() < 5.0e-4, "cylinder depth {cy}");
    assert!((cz - 0.05).abs() < 1.0e-4, "cylinder height {cz}");
    let expected = std::f64::consts::PI * 0.01 * 0.01 * 0.05;
    let cvol = cmesh.volume();
    assert!(
        (cvol - expected).abs() / expected < 0.02,
        "cylinder volume {cvol}, expected {expected}"
    );
    let _ = box_solid(1.0, 1.0, 1.0);
}

#[test]
fn doubling_the_thickness_doubles_the_volume() {
    let thin = Plate {
        length: 0.40,
        height: 0.12,
        thickness: 0.004,
    };
    let thick = Plate {
        thickness: 0.008,
        ..thin
    };
    let thin_vol = mesh_of(&thin.solid(), 1.0e-4).volume();
    let thick_vol = mesh_of(&thick.solid(), 1.0e-4).volume();
    assert!(
        (thick_vol / thin_vol - 2.0).abs() < 1.0e-6,
        "{thin_vol} -> {thick_vol}"
    );
    assert!((thick.mass_kg() / thin.mass_kg() - 2.0).abs() < 1.0e-12);
    assert!((thin.mass_kg() - thin.volume() * STEEL_DENSITY).abs() < 1.0e-12);
}

#[test]
fn step_and_stl_round_trip_the_plate() {
    let plate = Plate {
        length: 0.40,
        height: 0.12,
        thickness: 0.004,
    };
    let step = step_text(&plate.solid(), "bracket.step");
    assert!(step.starts_with("ISO-10303-21;"));
    assert!(step.contains("MANIFOLD_SOLID_BREP"));
    assert!(step.contains("0.4"));
    assert!(step.contains("FILE_SCHEMA(('ISO-10303-042'));") || step.contains("ISO-10303-042"));
    ruststep::parser::parse(&step).expect("STEP text did not parse");

    let bytes = stl_bytes(&plate.solid(), 1.0e-4);
    let mesh = stl::read(Cursor::new(&bytes), StlType::Binary).expect("stl read");
    let (dx, dy, dz) = extent(&mesh);
    assert!((dx - 0.004).abs() < 1.0e-4, "stl thickness {dx}");
    assert!((dy - 0.12).abs() < 1.0e-4, "stl height {dy}");
    assert!((dz - 0.40).abs() < 1.0e-4, "stl length {dz}");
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
    let thin_crush = crush_of(thin);
    let thick_crush = crush_of(thick);
    assert!(thin_crush.is_finite() && thick_crush.is_finite());
    assert!(thin_crush > 0.0, "thin plate did not shorten: {thin_crush}");
    assert!(
        thick_crush > 0.0,
        "thick plate did not shorten: {thick_crush}"
    );
    assert!(
        thin_crush < thin.thickness && thick_crush < thick.thickness,
        "a plate crushed through itself: {thin_crush}, {thick_crush}"
    );
    let gap = (thin_crush - thick_crush).abs();
    assert!(
        gap > 1.0e-4,
        "doubling the thickness did not change the crush ({thin_crush} vs {thick_crush})"
    );
}

fn near(got: f64, expect: f64, tol: f64) -> bool {
    (got - expect).abs() <= tol
}

#[test]
fn a_sketch_meets_distance_horizontal_and_vertical_constraints() {
    let mut s = Sketch::new();
    let a = s.point(Point2::new(0.2, -0.3));
    let b = s.point(Point2::new(2.0, 1.0));
    s.fix(a, Point2::new(0.0, 0.0)).unwrap();
    s.fix_x(b, 3.0).unwrap();
    s.distance(a, b, 5.0).unwrap();
    let pts = s.solve().expect("3-4-5");
    assert!(near(pts[a].x, 0.0, 1.0e-9) && near(pts[a].y, 0.0, 1.0e-9));
    assert!(near(pts[b].x, 3.0, 1.0e-9), "x {}", pts[b].x);
    assert!(near(pts[b].y, 4.0, 1.0e-9), "y {}", pts[b].y);

    let mut rect = Sketch::new();
    let p0 = rect.point(Point2::new(0.01, -0.02));
    let p1 = rect.point(Point2::new(0.07, 0.01));
    let p2 = rect.point(Point2::new(0.11, 0.09));
    let p3 = rect.point(Point2::new(-0.02, 0.04));
    rect.fix(p0, Point2::new(0.0, 0.0)).unwrap();
    rect.horizontal(p0, p1).unwrap();
    rect.vertical(p1, p2).unwrap();
    rect.horizontal(p2, p3).unwrap();
    rect.vertical(p3, p0).unwrap();
    rect.horizontal_distance(p0, p1, 0.08).unwrap();
    rect.vertical_distance(p0, p3, 0.05).unwrap();
    let r = rect.solve().expect("rectangle");
    assert!(
        near(r[p1].x, 0.08, 1.0e-9) && near(r[p1].y, 0.0, 1.0e-9),
        "{:?}",
        r[p1]
    );
    assert!(
        near(r[p2].x, 0.08, 1.0e-9) && near(r[p2].y, 0.05, 1.0e-9),
        "{:?}",
        r[p2]
    );
    assert!(
        near(r[p3].x, 0.0, 1.0e-9) && near(r[p3].y, 0.05, 1.0e-9),
        "{:?}",
        r[p3]
    );

    let mut same = Sketch::new();
    let c0 = same.point(Point2::new(1.0, 1.0));
    let c1 = same.point(Point2::new(2.0, 3.0));
    same.fix(c0, Point2::new(0.4, 0.7)).unwrap();
    same.coincident(c0, c1).unwrap();
    let c = same.solve().expect("coincident");
    assert!(near(c[c1].x, 0.4, 1.0e-9) && near(c[c1].y, 0.7, 1.0e-9));
}

#[test]
fn a_contradictory_sketch_is_refused() {
    let mut s = Sketch::new();
    let a = s.point(Point2::new(0.0, 0.0));
    let b = s.point(Point2::new(1.0, 0.0));
    s.fix(a, Point2::new(0.0, 0.0)).unwrap();
    s.fix(b, Point2::new(1.0, 0.0)).unwrap();
    s.distance(a, b, 5.0).unwrap();
    let err = s.solve().expect_err("fixed 1 m apart and also 5 m apart");
    assert!(err.contains("not met") || err.contains("failed"), "{err}");
    assert!(Sketch::new().distance(0, 1, 0.0).is_err());
    assert!(Sketch::new().fix(3, Point2::new(0.0, 0.0)).is_err());
    assert!(Sketch::new().arc_angle(0, 1, 2, 0.0).is_err());
}

#[test]
fn an_arc_radius_and_a_quarter_turn_solve() {
    let mut s = Sketch::new();
    let center = s.point(Point2::new(0.001, -0.002));
    let start = s.point(Point2::new(0.018, 0.003));
    let end = s.point(Point2::new(0.002, 0.019));
    s.fix(center, Point2::new(0.0, 0.0)).unwrap();
    s.fix_y(start, 0.0).unwrap();
    s.arc_radius(center, start, end, 0.02).unwrap();
    s.arc_angle(center, start, end, std::f64::consts::FRAC_PI_2)
        .unwrap();
    let pts = s.solve().expect("quarter circle");
    assert!(near(pts[start].x.hypot(pts[start].y), 0.02, 1.0e-9));
    assert!(near(pts[end].x.hypot(pts[end].y), 0.02, 1.0e-9));
    assert!(near(pts[start].y, 0.0, 1.0e-9), "start {:?}", pts[start]);
    // Counter-clockwise from the positive x axis through a quarter turn lands on +y.
    assert!(
        pts[start].x > 0.0 && near(pts[end].x, 0.0, 1.0e-8) && pts[end].y > 0.0,
        "end {:?}",
        pts[end]
    );
}

/// Hand section of the 60 × 50 × 1.8 mm tube, worked in millimetres.
///
/// Inner sides 60 - 2×1.8 = 56.4 mm and 50 - 2×1.8 = 46.4 mm.
/// Area 60×50 - 56.4×46.4 = 3000 - 2616.96 = 383.04 mm².
/// I about the 60 mm axis: (60×50³ - 56.4×46.4³) / 12.
/// 50³ = 125000, 60×125000 = 7_500_000.
/// 46.4² = 2152.96, 46.4³ = 99897.344, 56.4×99897.344 = 5_634_210.2016.
/// (7_500_000 - 5_634_210.2016) / 12 = 155_482.4832 mm⁴.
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
    // The same area written as the four walls, corners counted once: 2 t (B + H - 2 t).
    let walls = 2.0 * 0.0018 * (0.060 + 0.050 - 2.0 * 0.0018);
    assert!(near(rail.area(), walls, 1.0e-12), "{walls}");
    assert!(near(rail.second_moment_about_width(), i_width, 1.0e-16));
    assert!(near(rail.second_moment_about_height(), i_height, 1.0e-16));
    // The same I from the four walls. Flanges take the full width and the corner
    // squares; webs run between the flanges. d is the flange centroid's offset.
    let b = 0.060_f64;
    let h = 0.050_f64;
    let t = 0.0018_f64;
    let d = (h - t) / 2.0;
    let flanges = 2.0 * (b * t.powi(3) / 12.0 + b * t * d * d);
    let webs = 2.0 * (t * (h - 2.0 * t).powi(3) / 12.0);
    assert!(near(i_width, flanges + webs, 1.0e-15), "{}", flanges + webs);

    let e = 210.0e9;
    let sy = 365.0e6;
    let length = 0.300;
    let k = e * area / length;
    assert!(near(k, 268_128_000.0, 1.0), "axial stiffness {k}");
    assert!(near(rail.axial_stiffness(), k, 1.0e-6));
    let yield_strain = sy / e;
    assert!(near(yield_strain, 365.0 / 210_000.0, 1.0e-15));
    assert!(near(rail.yield_strain(), yield_strain, 1.0e-15));
    let squash = sy * area;
    assert!(near(squash, 139_809.6, 1.0e-4), "squash {squash}");
    assert!(near(rail.squash_force(), squash, 1.0e-4));
    // Four longerons, each k/4, reach yield at strain sigma/E. The sum of the
    // forces k_i * strain * L is the squash load.
    let force = 4.0 * rail.longeron_stiffness() * rail.yield_strain() * length;
    assert!(near(force, squash, 1.0e-4), "spring force at yield {force}");

    let m_width = sy * i_width / (0.050 / 2.0);
    let m_height = sy * i_height / (0.060 / 2.0);
    assert!(near(rail.yield_moment_about_width(), m_width, 1.0e-6));
    assert!(near(rail.yield_moment_about_height(), m_height, 1.0e-6));

    let mass = 7850.0 * area * length;
    assert!(near(mass, 0.9020592, 1.0e-9), "mass {mass}");
    assert!(near(rail.mass_kg(), mass, 1.0e-9));

    // A thicker wall uses the same formulas. 2.0 mm: A = 2*0.002*(0.06+0.05-0.004) = 0.000424.
    let thicker = CrashRail {
        wall: 0.002,
        ..rail
    };
    assert!(
        near(thicker.area(), 0.000424, 1.0e-12),
        "{}",
        thicker.area()
    );
    assert!(thicker.axial_stiffness() > rail.axial_stiffness());
}

/// Fillet 5 mm on the 60 × 50 × 1.8 mm tube.
///
/// Outer rounded area 60×50 - (4-π)×5².
/// Inner sides 56.4 mm and 46.4 mm, inner radius 5-1.8 = 3.2 mm.
/// Wall area is the difference. The sharp area, 383.04 mm², is larger.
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
    // 370.370 mm², from the millimetre arithmetic above.
    assert!(
        near(area, 370.3699075669853e-6, 1.0e-15),
        "hand area {area}"
    );
    assert!(near(rail.area(), area, 1.0e-12), "{}", rail.area());
    assert!(rail.area() < sharp.area());
    assert!(rail.second_moment_about_width() < sharp.second_moment_about_width());
    assert!(rail.second_moment_about_height() < sharp.second_moment_about_height());
    assert!(near(
        rail.second_moment_about_width(),
        1.4766992191245928e-7,
        1.0e-16
    ));
    assert!(near(
        rail.second_moment_about_height(),
        1.950180311150309e-7,
        1.0e-16
    ));
    let squash = 365.0e6 * area;
    assert!(
        near(rail.squash_force(), squash, 1.0e-4),
        "{}",
        rail.squash_force()
    );
    // Changing the fillet, one driving dimension, rebuilds the section.
    let larger = CrashRail {
        fillet: 0.008,
        ..rail
    };
    assert!(larger.area() < rail.area());
    let wider = CrashRail {
        outer_width: 0.080,
        ..rail
    };
    let (_, _, dz) = extent(&mesh_of(&wider.solid().expect("wider rail"), 1.0e-4));
    assert!(near(dz, 0.080, 1.0e-4), "width {dz}");
    assert!(wider.area() > rail.area());
    let profile = rail.profile().expect("filleted profile");
    assert!(near(profile.outer_arcs[0].radius, 0.005, 1.0e-12));
    assert!(near(profile.inner_arcs[0].radius, 0.0032, 1.0e-12));
    // Bottom tangent of the bottom-left fillet sits on the bottom face, one radius in.
    assert!(near(profile.outer_arcs[0].end.x, 0.005, 1.0e-9));
    assert!(near(profile.outer_arcs[0].end.y, 0.0, 1.0e-9));
    // The radius meets that wall at a right angle.
    let radius_y = profile.outer_arcs[0].center.y - profile.outer_arcs[0].end.y;
    assert!(near(radius_y, 0.005, 1.0e-9), "radius {radius_y}");
    assert!(near(
        profile.outer_arcs[0].center.x,
        profile.outer_arcs[0].end.x,
        1.0e-9
    ));
}

#[test]
fn the_extruded_rail_is_the_solved_sketch() {
    let rail = CrashRail::front_rail();
    let profile = rail.profile().expect("profile");
    // The metal corner is the fillet midpoint, inset from the sharp corner.
    let inset = 0.005 * (1.0 - 1.0 / 2.0_f64.sqrt());
    assert!(
        near(profile.outer[0].x, inset, 1.0e-9) && near(profile.outer[0].y, inset, 1.0e-9),
        "{:?}",
        profile.outer[0]
    );
    assert!(near(profile.outer_arcs[1].end.x, 0.060, 1.0e-9));
    assert!(near(profile.outer_arcs[2].end.y, 0.050, 1.0e-9));
    assert!(near(profile.outer_arcs[0].start.x, 0.0, 1.0e-9));

    let solid = rail.solid().expect("solid");
    // The fillet is a quarter circle. A coarser mesh trims it; 0.02 mm keeps the
    // volume with the section rather than with the sharp-corner tube.
    let mesh = mesh_of(&solid, 2.0e-5);
    let (dx, dy, dz) = extent(&mesh);
    assert!(near(dx, 0.300, 1.0e-6), "length {dx}");
    assert!(near(dy, 0.050, 1.0e-6), "height {dy}");
    assert!(near(dz, 0.060, 1.0e-6), "width {dz}");
    let (min, _) = bounds(&mesh);
    assert!(near(min.y, 0.050, 1.0e-6), "clearance {}", min.y);
    let vol = mesh.volume();
    let expect = rail.area() * rail.length;
    let sharp = CrashRail {
        fillet: 0.0,
        ..rail
    };
    let sharp_vol = sharp.area() * sharp.length;
    let solid_box = 0.060 * 0.050 * 0.300;
    assert!(
        (vol - expect).abs() / expect < 5.0e-4,
        "tube volume {vol}, section {expect}, solid box {solid_box}"
    );
    assert!(
        (vol - expect).abs() < (vol - sharp_vol).abs(),
        "volume {vol} is closer to the sharp tube {sharp_vol} than to the fillet {expect}"
    );
    assert!(
        (vol - solid_box).abs() / solid_box > 0.5,
        "the extrusion ignored the hole: volume {vol}"
    );

    let step = step_text(&solid, "front-rail.step");
    assert!(step.contains("MANIFOLD_SOLID_BREP"));
    ruststep::parser::parse(&step).expect("rail STEP");

    let bytes = stl_bytes(&solid, 1.0e-4);
    let read_back = stl::read(Cursor::new(&bytes), StlType::Binary).expect("rail stl");
    let (sx, sy, sz) = extent(&read_back);
    assert!(near(sx, 0.300, 1.0e-3), "stl length {sx}");
    assert!(near(sy, 0.050, 1.0e-3), "stl height {sy}");
    assert!(near(sz, 0.060, 1.0e-3), "stl width {sz}");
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
    let area = rail.area();
    let k_hand = 210.0e9 * area / 0.300;
    assert!(
        near(4.0 * mat.stiffness, k_hand, 1.0e-4),
        "{}",
        mat.stiffness
    );
    let c_hand = 0.02 * (k_hand * (7850.0 * area * 0.300)).sqrt() / 4.0;
    assert!(near(mat.damping, c_hand, 1.0e-6), "damping {}", mat.damping);
    let mass: f64 = body.nodes.iter().map(|n| n.mass).sum();
    assert!(near(mass, 7850.0 * area * 0.300, 1.0e-9), "mass {mass}");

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
    let mut min_x = f64::MAX;
    let mut max_x = f64::MIN;
    for p in &world.sim.pos {
        assert!(p.x.is_finite() && p.y.is_finite() && p.z.is_finite());
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
    }
    let extent = max_x - min_x;
    assert!(
        extent < rail.length && extent > rail.length * 0.9,
        "extent {extent}"
    );
}
