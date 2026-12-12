//! Pure-Rust analytical CAD sections, sheet-metal fold mechanics, and crash `.bsn` builders.

pub mod fold;
pub mod rail;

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

/// 2D profile point in metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point2 {
    pub x: f64,
    pub y: f64,
}

impl Point2 {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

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
