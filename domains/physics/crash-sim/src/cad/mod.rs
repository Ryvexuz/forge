//! Dimension-driven parts on the truck CAD kernel (Apache-2.0).
//!
//! A plate is a solid swept from its three dimensions. Changing one dimension rebuilds the
//! solid. The same dimensions become a node-beam body the crash sim can throw at a wall, and
//! the solid writes to STEP and STL. The beam model is not a steel FEM: its stiffness is
//! `2.5e8 * thickness` so a thicker plate is stiffer and the 0.1 ms step stays stable.
//!
//! A crash rail is a constrained 2D section (`sketch`) extruded along its length. The
//! default front rail fillets the corners by 5 mm. Its longeron stiffness and squash yield
//! come from the steel and the section (`rail`). Folding that section, and the lower
//! folding load of the tube, are opt-in (`fold`). The default folding load uses the
//! symmetric mode with κ and the 365 MPa yield.

mod fold;
mod rail;
mod sketch;

pub use fold::{
    average_flow_stress_pa, half_fold_length, mean_fold_force, mode_b_fold_force,
    pre_kappa_fold_force, Bend, FoldedRail, Pose2, SectionPoint, SheetFold, AJ1984_HALF_FOLD_COEFF,
    AJ1984_KAPPA, AJ1984_MEAN_COEFF, MODE_B_CUBE_COEFF, MODE_B_OFFSET, MODE_B_SQUARE_COEFF,
    MODE_B_UPPER_FRONT_RAIL_N, SYMMETRIC_MODE_MIN_SIDE_RATIO, THIN_WALL_MIN_SIDE_RATIO,
};
pub use rail::{
    CrashRail, SectionArc, TubeProfile, AXIAL_DAMPING_RATIO, DP590_TENSILE_PA, DP590_YIELD_PA,
    FRONT_RAIL_FILLET_M, STEEL_YOUNG_PA,
};
pub use sketch::{Point2, Sketch};

use truck_meshalgo::prelude::*;
use truck_modeling::builder;
use truck_modeling::{Point3, Rad, Solid, Vector3};
use truck_polymesh::stl::{self, StlType};
use truck_stepio::out;

/// Mild steel, kg/m³. Plate mass is the solid volume times this. The rail uses it on `A L`.
pub const STEEL_DENSITY: f64 = 7850.0;

/// A rectangular plate. `thickness` is along x, `height` along y, `length` along z.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plate {
    pub length: f64,
    pub height: f64,
    pub thickness: f64,
}

impl Plate {
    pub fn volume(&self) -> f64 {
        self.length * self.height * self.thickness
    }

    pub fn mass_kg(&self) -> f64 {
        self.volume() * STEEL_DENSITY
    }

    /// Beam stiffness (N/m) used when this plate is crashed as a node-beam box.
    /// Scaled by thickness, and kept under the explicit step limit at 0.1 ms.
    pub fn beam_stiffness(&self) -> f64 {
        2.5e8 * self.thickness
    }

    pub fn solid(&self) -> Solid {
        box_solid(self.thickness, self.height, self.length)
    }
}

/// A box from the origin to `(dx, dy, dz)`, built by three translations sweeps.
pub fn box_solid(dx: f64, dy: f64, dz: f64) -> Solid {
    let v = builder::vertex(Point3::origin());
    let e = builder::tsweep(&v, Vector3::new(dx, 0.0, 0.0));
    let f = builder::tsweep(&e, Vector3::new(0.0, dy, 0.0));
    builder::tsweep(&f, Vector3::new(0.0, 0.0, dz))
}

/// A cylinder of `radius` and `height` along z, from a full revolution and one sweep.
pub fn cylinder_solid(radius: f64, height: f64) -> Solid {
    let origin = Point3::origin();
    let start = builder::vertex(Point3::new(radius, 0.0, 0.0));
    // An angle past a full turn closes the circle. truck treats that as a whole revolution.
    let circle = builder::rsweep(&start, origin, Vector3::unit_z(), Rad(7.0));
    let disk = builder::try_attach_plane(&[circle]).expect("the circle did not make a disk");
    builder::tsweep(&disk, Vector3::new(0.0, 0.0, height))
}

/// Closed triangle mesh of a solid. `tol` is the tessellation tolerance in metres.
pub fn mesh_of(solid: &Solid, tol: f64) -> PolygonMesh {
    let mut mesh = solid.triangulation(tol).to_polygon();
    mesh.put_together_same_attrs(1.0e-6);
    mesh
}

/// Axis-aligned bounds `(min, max)` of a mesh.
pub fn bounds(mesh: &PolygonMesh) -> (Point3, Point3) {
    let mut min = Point3::new(f64::MAX, f64::MAX, f64::MAX);
    let mut max = Point3::new(f64::MIN, f64::MIN, f64::MIN);
    for p in mesh.positions() {
        min.x = min.x.min(p.x);
        min.y = min.y.min(p.y);
        min.z = min.z.min(p.z);
        max.x = max.x.max(p.x);
        max.y = max.y.max(p.y);
        max.z = max.z.max(p.z);
    }
    (min, max)
}

/// ISO-10303-21 text for one solid. The timestamp is fixed so two calls match.
pub fn step_text(solid: &Solid, file_name: &str) -> String {
    let compressed = solid.compress();
    out::CompleteStepDisplay::new(
        out::StepModel::from(&compressed),
        out::StepHeaderDescriptor {
            file_name: file_name.to_string(),
            time_stamp: "2026-11-29T00:00:00".to_string(),
            authors: vec!["crash-sim".to_string()],
            organization: vec!["crash-sim".to_string()],
            organization_system: "truck 0.6".to_string(),
            authorization: "none".to_string(),
        },
    )
    .to_string()
}

/// Binary STL of a solid.
pub fn stl_bytes(solid: &Solid, tol: f64) -> Vec<u8> {
    let mesh = mesh_of(solid, tol);
    let mut buf = Vec::new();
    stl::write(&mesh, &mut buf, StlType::Binary).expect("stl write");
    buf
}

/// A `.bsn` box of this plate, moving at `speed` m/s toward a wall `gap` metres ahead of
/// its front face. Node mass is the steel mass of the solid, split over the 8 corners.
pub fn plate_crash_bsn(plate: Plate, speed: f64, gap: f64) -> String {
    let t = plate.thickness;
    let h = plate.height;
    let l = plate.length;
    let m = plate.mass_kg() / 8.0;
    let k = plate.beam_stiffness();
    let wall = t + gap;
    let corners = [
        (0.0, 0.0, 0.0),
        (t, 0.0, 0.0),
        (t, h, 0.0),
        (0.0, h, 0.0),
        (0.0, 0.0, l),
        (t, 0.0, l),
        (t, h, l),
        (0.0, h, l),
    ];
    let mut s = format!("bsn 1\nmaterial plate stiffness {k} damping 200 yield_strain 0.02\n");
    for (i, (x, y, z)) in corners.iter().enumerate() {
        s.push_str(&format!("node {i} {x} {y} {z} mass {m}\n"));
    }
    for a in 0..8 {
        for b in (a + 1)..8 {
            s.push_str(&format!("beam {a} {b} plate\n"));
        }
    }
    s.push_str("group body 0 1 2 3 4 5 6 7\n");
    s.push_str(&format!("velocity body {speed} 0 0\n"));
    s.push_str(&format!("plane {wall} 0 0 -1 0 0\n"));
    s
}
