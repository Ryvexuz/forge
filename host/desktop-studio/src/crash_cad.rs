//! Host-level CAD composition (`domains/cad/{brep-kernel, constraint-sketch}` +
//! `domains/physics/crash-sim`), replacing legacy `truck-*`/`ezpz`/`ruststep` deps.

use brep_kernel::brep::{BoundingBox, MassProperties, SketchPlaneFrame, Solid};
use brep_kernel::config::{BrepConfig, BrepLimits};
use brep_kernel::step::{export_step_solid, import_step_solid, StepImportReport};
use constraint_sketch::constraint::{Axis, Constraint};
use constraint_sketch::geom::Point;
use constraint_sketch::solve::{solve, SolveOptions};
use crash_sim::cad::{CrashRail, Plate};
use live_link::export_binary_stl_bytes;

pub fn default_brep_config() -> BrepConfig {
    let mut cfg = BrepConfig::from_limits(BrepLimits {
        max_input_bytes: 4_194_304,
        max_output_bytes: 16_777_216,
        max_entities: 65_536,
        max_faces: 4096,
        max_edges: 16_384,
        max_vertices: 16_384,
        max_nurbs_degree: 12,
        max_nurbs_poles: 256,
        coord_abs_max_mm: 1e6,
        length_min_mm: 1e-4,
        length_max_mm: 1e5,
        radius_min_mm: 1e-3,
        radius_max_mm: 1e4,
        weight_min: 1e-6,
        weight_max: 1e6,
        length_tol_mm: 1e-5,
        normal_tol: 1e-6,
        volume_abs_tol_mm3: 1e-4,
        volume_rel_tol: 1e-8,
        area_abs_tol_mm2: 1e-4,
        area_rel_tol: 1e-8,
        seed: 20261206,
    })
    .expect("valid default brep limits");
    cfg.length_min_mm = 0.01;
    cfg.radius_min_mm = 0.01;
    cfg
}

/// Builds a B-rep box `[0, dx] x [0, dy] x [0, dz]` in metres (converted to brep-kernel mm).
pub fn box_solid(dx_m: f64, dy_m: f64, dz_m: f64) -> Result<Solid, String> {
    Solid::box_mm(
        dx_m * 1000.0,
        dy_m * 1000.0,
        dz_m * 1000.0,
        &default_brep_config(),
    )
    .map_err(|e| format!("{e}"))
}

/// Builds a B-rep plate solid for `plate`.
pub fn plate_solid(plate: Plate) -> Result<Solid, String> {
    box_solid(plate.thickness, plate.height, plate.length)
}

/// Builds a B-rep cylinder of `radius_m` and `height_m` by 360-degree revolution.
pub fn cylinder_solid(radius_m: f64, height_m: f64) -> Result<Solid, String> {
    let r = radius_m * 1000.0;
    let h = height_m * 1000.0;
    Solid::revolve_profile_rz(
        &[[0.0, 0.0], [r, 0.0], [r, h], [0.0, h]],
        [0.0, 0.0],
        [0.0, 1.0],
        360.0,
        1,
        &default_brep_config(),
    )
    .map_err(|e| format!("{e}"))
}

/// Extrudes the outer closed contour of a [`CrashRail`] along `+X` in brep-kernel (mm).
pub fn crash_rail_solid(rail: &CrashRail) -> Result<Solid, String> {
    let prof = rail.profile()?;
    let pts_mm: Vec<[f64; 2]> = if rail.fillet == 0.0 {
        prof.outer
            .iter()
            .map(|p| [p.x * 1000.0, (p.y + rail.ground_clearance) * 1000.0])
            .collect()
    } else {
        // Sample each corner arc counter-clockwise in mm for crisp rounded profile B-rep.
        let mut out = Vec::with_capacity(32);
        let segs = 6usize;
        for arc in &prof.outer_arcs {
            let a0 = (arc.start.y - arc.center.y).atan2(arc.start.x - arc.center.x);
            let mut a1 = (arc.end.y - arc.center.y).atan2(arc.end.x - arc.center.x);
            while a1 <= a0 {
                a1 += std::f64::consts::TAU;
            }
            for k in 0..=segs {
                let t = k as f64 / segs as f64;
                let ang = a0 + (a1 - a0) * t;
                let x = arc.center.x + arc.radius * ang.cos();
                let y = arc.center.y + arc.radius * ang.sin() + rail.ground_clearance;
                out.push([x * 1000.0, y * 1000.0]);
            }
        }
        out
    };
    let plane = SketchPlaneFrame::yz();
    Solid::extrude_profile_on_plane(
        plane,
        &pts_mm,
        rail.length * 1000.0,
        1,
        2,
        &default_brep_config(),
    )
    .map_err(|e| format!("{e}"))
}

pub fn solid_bounds_m(solid: &Solid) -> Result<BoundingBox, String> {
    solid.bounds().map_err(|e| format!("{e}"))
}

pub fn solid_mass_properties(solid: &Solid) -> Result<MassProperties, String> {
    solid.mass_properties().map_err(|e| format!("{e}"))
}

pub fn step_text(solid: &Solid) -> Result<String, String> {
    export_step_solid(solid, &default_brep_config()).map_err(|e| format!("{e}"))
}

pub fn step_round_trip(step: &str) -> Result<StepImportReport, String> {
    import_step_solid(step, &default_brep_config()).map_err(|e| format!("{e}"))
}

/// Writes an axis-aligned box solid as binary STL bytes via `live_link::export_binary_stl_bytes`.
pub fn box_stl_bytes(dx_m: f64, dy_m: f64, dz_m: f64) -> Result<Vec<u8>, String> {
    let (x, y, z) = (dx_m as f32, dy_m as f32, dz_m as f32);
    let positions = [
        [0.0, 0.0, 0.0],
        [x, 0.0, 0.0],
        [x, y, 0.0],
        [0.0, y, 0.0],
        [0.0, 0.0, z],
        [x, 0.0, z],
        [x, y, z],
        [0.0, y, z],
    ];
    let indices = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [1, 2, 6],
        [1, 6, 5],
        [2, 3, 7],
        [2, 7, 6],
        [3, 0, 4],
        [3, 4, 7],
    ];
    export_binary_stl_bytes("broadsword-cad-solid", &positions, &indices)
}

/// Solves a 2D parametric rectangle sketch using Forge `domains/cad/constraint-sketch`.
pub fn solve_rectangle_sketch(width: f64, height: f64) -> Result<Vec<Point>, String> {
    let mut pts = vec![
        Point { x: 0.01, y: -0.02 },
        Point { x: width * 0.9, y: 0.01 },
        Point { x: width * 1.1, y: height * 1.1 },
        Point { x: -0.02, y: height * 0.9 },
    ];
    let constraints = vec![
        Constraint::Fix { point: 0, axis: Axis::X, value: 0.0 },
        Constraint::Fix { point: 0, axis: Axis::Y, value: 0.0 },
        Constraint::Fix { point: 1, axis: Axis::Y, value: 0.0 },
        Constraint::Fix { point: 3, axis: Axis::X, value: 0.0 },
        Constraint::Distance { a: 0, b: 1, distance: width },
        Constraint::Distance { a: 0, b: 3, distance: height },
        Constraint::Parallel { a: 0, b: 1, c: 3, d: 2 },
        Constraint::Parallel { a: 1, b: 2, c: 0, d: 3 },
        Constraint::Distance { a: 3, b: 2, distance: width },
        Constraint::Distance { a: 1, b: 2, distance: height },
    ];
    let opts = SolveOptions {
        max_iterations: 64,
        residual_tolerance: 1e-11,
        rank_tolerance: 1e-12,
    };
    solve(&mut pts, &constraints, opts).map_err(|e| format!("constraint-sketch failed: {e:?}"))?;
    Ok(pts)
}
