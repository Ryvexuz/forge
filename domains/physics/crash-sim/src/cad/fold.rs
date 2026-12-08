//! Sheet-metal folds of a CAD section, and the crash load of a folded rail.
//!
//! The Stage 8 rail (`rail`) is a constrained sketch extruded into a rectangular tube.
//! The default corners are filleted by 5 mm. A zero fillet is the sharp rectangle.
//! Its `crash_bsn` yields at the squash load, the force that yields the whole section in
//! pure compression. A thin tube crushed end-on does not do that. The walls fold, and the
//! mean force of those folds is lower. This module folds the solved section as sheet metal
//! and writes a separate `.bsn` whose plateau is that folding load.
//!
//! Nothing here is on by default. `CrashRail::crash_bsn` is unchanged. No scene file calls
//! this, and the NHTSA cars are not read.
//!
//! The fold geometry is plain arithmetic on the solved sketch. There is no OpenCascade and
//! no new crate: the sketch solver and the solid kernel stay the ones `rail` already uses.
//!
//! ## What the folding load is
//!
//! For a square tube in the symmetric folding mode, secondary accounts of Abramowicz and
//! Jones (Int. J. Impact Eng., 1984) give
//!
//! ```text
//! M0 = σ0 t² / 4
//! Pm / M0 = 52.22 (C / t)^(1/3)
//! H = 0.99 C^(2/3) t^(1/3)
//! ```
//!
//! `M0` is the fully plastic moment per unit length of the wall, `C` the side, `t` the
//! thickness, `H` the half-length of one fold. The 52.22 already includes their effective
//! crushing distance κ = 0.73: a fold of length `2H` only shortens the tube by `2H κ`
//! before it packs. This task did not read the 1984 paper. The coefficient is the one
//! Tuljapure, Sarawade and Hupare (IOSR-JMCE, 2015) use in a worked example (80.356 kN),
//! and the one a 2026 crash-box note attributes to the same paper when it reproduces
//! Ronchietto's 34.53 kN and a 70 mm × 50 mm rectangular example at 32.78 kN. Those three
//! arithmetic checks are tests. They are not a fit to a crash pulse.
//!
//! For a rectangle the same sources take `C` as the mean of the two outer sides. The Stage
//! 8 section is 60 mm × 50 mm, so `C` is 55 mm. The default rail sketch fillets those
//! corners by 5 mm. The fillet changes the area. It does not change the outer sides, so
//! this load is the same number on the filleted tube and on the sharp one.
//!
//! `σ0` is the rail's yield, 365 MPa. That is the default flow stress. The mean of yield
//! and tensile strength is computed and not used as the plateau. Nothing here is raised
//! for strain rate. Two published Cowper-Symonds pairs for mild steel differ by a lot;
//! neither is applied. The static force is the whole model.
//!
//! Abramowicz and Jones expect the symmetric mode only for `C/t` above about 40.8. Below
//! about 7.5 the mode is extensional and this function refuses the section. Between the
//! two, the mode they expect is asymmetric mixed mode B. The front rail sits there
//! (`C/t` ≈ 30.6). A review writes that mode's coefficient as
//! `35.54 (C/t)^(1/3) + 1.65 (C/t)^(2/3) + 1`, and it is not clear from the review whether
//! that expression already includes κ. This code does not switch to it. The crash beams
//! use the symmetric 52.22 expression anyway, and [`FoldedRail::in_symmetric_band`] is
//! false for the front rail so the mismatch stays visible.
//!
//! ## What the crash body is
//!
//! The folded sheet's crash file has the same eight outer corners and the same four axial
//! longerons as `CrashRail::crash_bsn`. The elastic stiffness is still `E A / L` of the
//! section, split four ways, with the same damping ratio. The yield strain is `Pm / (E A)`,
//! so the four plateau forces sum to `Pm` instead of `σy A`.
//!
//! The sim then shortens those springs. It does not grow lobes, and the force does not
//! rise when the folds pack solid. `half_fold_length` and `effective_stroke` (`κ L`) are
//! reported and not meshed. A real tube's force climbs at densification; these springs
//! hold `Pm` until the sim's 50% strain abort. An open sheet (one bend, not a closed tube)
//! does not use `Pm`. Its plateau is the squash load of its own cross-section, `σy t`
//! times the developed length.

use super::rail::{
    CrashRail, TubeProfile, AXIAL_DAMPING_RATIO, DP590_TENSILE_PA, DP590_YIELD_PA, STEEL_YOUNG_PA,
};
use super::sketch::Point2;
use super::STEEL_DENSITY;

/// `Pm / M0` coefficient of the symmetric mode, including κ = 0.73.
pub const AJ1984_MEAN_COEFF: f64 = 52.22;

/// `H / (C^(2/3) t^(1/3))` of the symmetric mode.
pub const AJ1984_HALF_FOLD_COEFF: f64 = 0.99;

/// Effective crushing distance already baked into [`AJ1984_MEAN_COEFF`].
pub const AJ1984_KAPPA: f64 = 0.73;

/// `C/t` below which Abramowicz and Jones expect the extensional mode, not this formula.
pub const THIN_WALL_MIN_SIDE_RATIO: f64 = 7.5;

/// `C/t` above which they expect the symmetric mode. The formula is still evaluated below
/// this; [`FoldedRail::in_symmetric_band`] reports the distinction.
pub const SYMMETRIC_MODE_MIN_SIDE_RATIO: f64 = 40.8;

/// Mode B, as one review writes it: `35.54 (C/t)^(1/3) + 1.65 (C/t)^(2/3) + 1`, times `M0`.
/// It is not clear whether κ is already in those coefficients. [`mode_b_fold_force`] evaluates
/// them as written. [`MODE_B_UPPER_FRONT_RAIL_N`] is the other reading Lazlo stated for this rail.
pub const MODE_B_CUBE_COEFF: f64 = 35.54;
pub const MODE_B_SQUARE_COEFF: f64 = 1.65;
pub const MODE_B_OFFSET: f64 = 1.0;

/// Lazlo's upper reading of mode B for the front rail at 365 MPa, in newtons.
/// The expression above, on the same section, is the lower reading. This upper figure is
/// the one he stated. It is not recomputed from a second coefficient in this file.
pub const MODE_B_UPPER_FRONT_RAIL_N: f64 = 49_200.0;

/// Arc samples a radiused bend contributes to an open sheet's crash body, including the
/// far tangent. A sharp crease contributes no sample beyond the crease itself.
const CRASH_ARC_STEPS: u32 = 2;

/// One bend. `flange` is the straight neutral length before the bend. `angle` is in
/// radians, positive to the left of the direction of travel. `inner_radius` is the inside
/// of the metal; zero is a sharp crease.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bend {
    pub flange: f64,
    pub angle: f64,
    pub inner_radius: f64,
}

/// Where the neutral line starts, and which way the first flange runs. `dir_z` and `dir_y`
/// need not be a unit vector.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose2 {
    pub z: f64,
    pub y: f64,
    pub dir_z: f64,
    pub dir_y: f64,
}

impl Pose2 {
    /// The origin, traveling toward +z.
    pub fn along_z() -> Self {
        Self {
            z: 0.0,
            y: 0.0,
            dir_z: 1.0,
            dir_y: 0.0,
        }
    }
}

/// A point of the folded neutral line. `s` is the distance along that line from the start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SectionPoint {
    pub z: f64,
    pub y: f64,
    pub s: f64,
}

/// A flat blank and the bends that fold it. `k_factor` is the neutral axis as a fraction
/// of the thickness measured from the inner face. 0 is the inner face, 0.5 the mid-surface,
/// 1 the outer face. This is a geometric choice, not a measured K-factor for DP590.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetFold {
    pub thickness: f64,
    pub k_factor: f64,
    pub bends: Vec<Bend>,
    /// Straight neutral length after the last bend. Zero ends the part on that bend.
    pub tail: f64,
}

impl SheetFold {
    pub fn check(&self) -> Result<(), String> {
        if !self.thickness.is_finite() || self.thickness <= 0.0 {
            return Err("sheet thickness must be finite and > 0".into());
        }
        if !self.k_factor.is_finite() || !(0.0..=1.0).contains(&self.k_factor) {
            return Err("k-factor must be finite and from 0 to 1".into());
        }
        if !self.tail.is_finite() || self.tail < 0.0 {
            return Err("the tail after the last bend must be finite and >= 0".into());
        }
        if self.bends.is_empty() && self.tail <= 0.0 {
            return Err("a sheet needs a bend or a tail".into());
        }
        for (i, b) in self.bends.iter().enumerate() {
            if !b.flange.is_finite() || b.flange <= 0.0 {
                return Err(format!("bend {i} flange must be finite and > 0"));
            }
            if !b.angle.is_finite() || b.angle == 0.0 || b.angle.abs() >= std::f64::consts::PI {
                return Err(format!(
                    "bend {i} angle must be finite, not zero, and inside (-pi, pi)"
                ));
            }
            if !b.inner_radius.is_finite() || b.inner_radius < 0.0 {
                return Err(format!("bend {i} inner radius must be finite and >= 0"));
            }
        }
        Ok(())
    }

    /// Neutral arc of one bend: `|angle| * (inner radius + k-factor * thickness)`.
    pub fn bend_allowance(&self, bend: &Bend) -> Result<f64, String> {
        self.check()?;
        Ok(bend.angle.abs() * self.neutral_radius(bend))
    }

    /// Length of the flat neutral line: the flanges, the bend allowances and the tail.
    pub fn developed_length(&self) -> Result<f64, String> {
        self.check()?;
        let mut s = self.tail;
        for b in &self.bends {
            s += b.flange + b.angle.abs() * self.neutral_radius(b);
        }
        if !s.is_finite() {
            return Err("the developed length is not finite".into());
        }
        Ok(s)
    }

    /// Fold the blank from [`Pose2::along_z`]. `arc_steps` is the number of straight
    /// segments in each radiused bend, at least 1. A sharp crease ignores it.
    pub fn section(&self, arc_steps: u32) -> Result<Vec<SectionPoint>, String> {
        self.section_from(Pose2::along_z(), arc_steps)
    }

    pub fn section_from(&self, pose: Pose2, arc_steps: u32) -> Result<Vec<SectionPoint>, String> {
        self.check()?;
        let needs_arc = self.bends.iter().any(|b| self.neutral_radius(b) > 0.0);
        if needs_arc && arc_steps == 0 {
            return Err("a radiused bend needs at least one arc segment".into());
        }
        let dir_len = (pose.dir_z * pose.dir_z + pose.dir_y * pose.dir_y).sqrt();
        if !pose.z.is_finite() || !pose.y.is_finite() || !dir_len.is_finite() || dir_len == 0.0 {
            return Err("the fold pose must be finite and have a direction".into());
        }
        let mut z = pose.z;
        let mut y = pose.y;
        let mut dz = pose.dir_z / dir_len;
        let mut dy = pose.dir_y / dir_len;
        let mut s = 0.0;
        let mut pts = vec![SectionPoint { z, y, s }];
        for b in &self.bends {
            z += dz * b.flange;
            y += dy * b.flange;
            s += b.flange;
            if !z.is_finite() || !y.is_finite() {
                return Err("a fold coordinate is not finite".into());
            }
            pts.push(SectionPoint { z, y, s });
            let r = self.neutral_radius(b);
            if r > 0.0 {
                // The centre is to the left of travel for a positive angle.
                let side = b.angle.signum();
                let cz = z - dy * side * r;
                let cy = y + dz * side * r;
                let rz = z - cz;
                let ry = y - cy;
                let steps = arc_steps as f64;
                for i in 1..=arc_steps {
                    let ang = b.angle * (i as f64) / steps;
                    let (rz2, ry2) = rot(rz, ry, ang);
                    z = cz + rz2;
                    y = cy + ry2;
                    s += b.angle.abs() * r / steps;
                    if !z.is_finite() || !y.is_finite() {
                        return Err("a bend arc is not finite".into());
                    }
                    pts.push(SectionPoint { z, y, s });
                }
            }
            (dz, dy) = rot(dz, dy, b.angle);
        }
        if self.tail > 0.0 {
            z += dz * self.tail;
            y += dy * self.tail;
            s += self.tail;
            if !z.is_finite() || !y.is_finite() {
                return Err("the tail of the fold is not finite".into());
            }
            pts.push(SectionPoint { z, y, s });
        }
        Ok(pts)
    }

    /// A `.bsn` of this folded sheet extruded along x and thrown at a wall.
    ///
    /// The plateau is the squash load of the blank, `σy` times `thickness * developed
    /// length`. It is not the closed-tube folding load: an open sheet has no tube mode
    /// for that formula. The steel numbers are the rail's.
    pub fn crash_bsn(
        &self,
        extrusion: f64,
        speed: f64,
        gap: f64,
        clearance: f64,
    ) -> Result<String, String> {
        self.check()?;
        if self.bends.is_empty() {
            return Err("a fold needs at least one bend".into());
        }
        if !extrusion.is_finite() || extrusion <= 0.0 {
            return Err("the extrusion length must be finite and > 0".into());
        }
        if !speed.is_finite() || !gap.is_finite() || gap <= 0.0 {
            return Err("speed must be finite and the wall gap must be finite and > 0".into());
        }
        if !clearance.is_finite() || clearance < 0.0 {
            return Err("ground clearance must be finite and >= 0".into());
        }
        let developed = self.developed_length()?;
        let pts = self.section(CRASH_ARC_STEPS)?;
        let n = pts.len();
        if n < 2 {
            return Err("a folded sheet needs two stations".into());
        }
        let area = self.thickness * developed;
        let mass = STEEL_DENSITY * area * extrusion;
        let k_total = STEEL_YOUNG_PA * area / extrusion;
        let n_f = n as f64;
        let k = k_total / n_f;
        let c = AXIAL_DAMPING_RATIO * (k_total * mass).sqrt() / n_f;
        let yield_strain = DP590_YIELD_PA / STEEL_YOUNG_PA;
        let m = mass / (2.0 * n_f);
        if ![k, c, yield_strain, m]
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
        {
            return Err("the folded sheet's beam numbers are not finite and > 0".into());
        }
        write_axial_bsn(
            &AxialSpec {
                material: "fold",
                k,
                c,
                yield_strain,
                extrusion,
                clearance,
                mass: m,
                speed,
                gap,
            },
            &pts,
        )
    }

    fn neutral_radius(&self, bend: &Bend) -> f64 {
        bend.inner_radius + self.k_factor * self.thickness
    }
}

/// Mean folding load of a rectangular tube, newtons.
///
/// `side_a` and `side_b` are the outer sides. `C` is their mean. Refuses a section whose
/// `C/t` is below [`THIN_WALL_MIN_SIDE_RATIO`], and a wall thick enough to close the hole.
pub fn mean_fold_force(
    side_a: f64,
    side_b: f64,
    thickness: f64,
    flow_stress: f64,
) -> Result<f64, String> {
    let c = mean_side(side_a, side_b, thickness)?;
    check_flow(flow_stress)?;
    let m0 = flow_stress * thickness * thickness / 4.0;
    let pm = AJ1984_MEAN_COEFF * m0 * (c / thickness).cbrt();
    if !pm.is_finite() || pm <= 0.0 {
        return Err("the folding load is not finite and > 0".into());
    }
    Ok(pm)
}

/// The 1983 superfolding element, which omits the effective crushing distance.
///
/// The secondary account of that formula is the 1984 load times κ, about 27% lower.
/// It is a bound. It is not the crash plateau.
pub fn pre_kappa_fold_force(
    side_a: f64,
    side_b: f64,
    thickness: f64,
    flow_stress: f64,
) -> Result<f64, String> {
    Ok(mean_fold_force(side_a, side_b, thickness, flow_stress)? * AJ1984_KAPPA)
}

/// Asymmetric mixed mode B from the review's coefficients, times `M0`, with κ left as written.
/// The front rail is in this mode's `C/t` band. The crash plateau does not switch to this.
pub fn mode_b_fold_force(
    side_a: f64,
    side_b: f64,
    thickness: f64,
    flow_stress: f64,
) -> Result<f64, String> {
    let c = mean_side(side_a, side_b, thickness)?;
    check_flow(flow_stress)?;
    let ct = c / thickness;
    let cbrt = ct.cbrt();
    let coeff = MODE_B_CUBE_COEFF * cbrt + MODE_B_SQUARE_COEFF * cbrt * cbrt + MODE_B_OFFSET;
    let m0 = flow_stress * thickness * thickness / 4.0;
    let pm = coeff * m0;
    if !pm.is_finite() || pm <= 0.0 {
        return Err("the mode B folding load is not finite and > 0".into());
    }
    Ok(pm)
}

/// `(yield + tensile) / 2`. A published alternative flow stress. Not the default.
pub fn average_flow_stress_pa() -> f64 {
    0.5 * (DP590_YIELD_PA + DP590_TENSILE_PA)
}

/// Half-length of one symmetric fold, metres.
pub fn half_fold_length(side_a: f64, side_b: f64, thickness: f64) -> Result<f64, String> {
    let c = mean_side(side_a, side_b, thickness)?;
    let cbrt_c = c.cbrt();
    let h = AJ1984_HALF_FOLD_COEFF * cbrt_c * cbrt_c * thickness.cbrt();
    if !h.is_finite() || h <= 0.0 {
        return Err("the half-fold length is not finite and > 0".into());
    }
    Ok(h)
}

fn mean_side(side_a: f64, side_b: f64, thickness: f64) -> Result<f64, String> {
    if ![side_a, side_b, thickness]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
    {
        return Err("the sides and the thickness must be finite and > 0".into());
    }
    if thickness >= side_a || thickness >= side_b {
        return Err("the wall closes the section: it must be thinner than both outer sides".into());
    }
    let c = 0.5 * (side_a + side_b);
    if c / thickness < THIN_WALL_MIN_SIDE_RATIO {
        return Err(format!(
            "C/t = {} is below {THIN_WALL_MIN_SIDE_RATIO}, where this symmetric folding load does not apply",
            c / thickness
        ));
    }
    Ok(c)
}

fn check_flow(flow_stress: f64) -> Result<(), String> {
    if flow_stress.is_finite() && flow_stress > 0.0 {
        Ok(())
    } else {
        Err("the flow stress must be finite and > 0".into())
    }
}

/// The rail's section folded from its solved sketch, with the closed-tube folding load.
#[derive(Clone, Debug)]
pub struct FoldedRail {
    rail: CrashRail,
    profile: TubeProfile,
    mid: [Point2; 4],
    sheet: SheetFold,
    pose: Pose2,
}

impl FoldedRail {
    /// Fold `rail.profile()`.
    ///
    /// A sharp tube is four creases, inner radius 0 and k-factor 0, so a corner adds no
    /// arc the sketch does not have. A filleted tube follows the mid-surface: each corner
    /// is a quarter-circle whose neutral radius is the fillet minus half the wall, and the
    /// k-factor is 0.5 so that radius is the neutral line.
    pub fn from_rail(rail: &CrashRail) -> Result<Self, String> {
        let profile = rail.profile()?;
        let mid = std::array::from_fn(|i| {
            Point2::new(
                0.5 * (profile.outer[i].x + profile.inner[i].x),
                0.5 * (profile.outer[i].y + profile.inner[i].y),
            )
        });
        let (sheet, pose) = if rail.fillet == 0.0 {
            sharp_sheet(rail, &mid)?
        } else {
            filleted_sheet(rail, &profile)?
        };
        let pts = sheet.section_from(pose, 1)?;
        let end = pts.last().copied().ok_or("the fold produced no points")?;
        // A filleted loop starts on a straight, not on the corner `mid` names.
        let (home_z, home_y) = if rail.fillet == 0.0 {
            (mid[0].x, mid[0].y)
        } else {
            (pose.z, pose.y)
        };
        let close = (end.z - home_z).hypot(end.y - home_y);
        if close > 1.0e-8 {
            return Err(format!("the folded section missed its start by {close} m"));
        }
        Ok(Self {
            rail: *rail,
            profile,
            mid,
            sheet,
            pose,
        })
    }

    pub fn rail(&self) -> CrashRail {
        self.rail
    }

    pub fn profile(&self) -> TubeProfile {
        self.profile
    }

    /// Mid-surface corners, the average of the solved outer and inner corners.
    pub fn mid(&self) -> [Point2; 4] {
        self.mid
    }

    pub fn sheet(&self) -> &SheetFold {
        &self.sheet
    }

    /// The folded neutral line, closed back onto its start.
    pub fn neutral_section(&self) -> Result<Vec<SectionPoint>, String> {
        self.sheet.section_from(self.pose, 1)
    }

    /// `Pm` for this rail's outer sides, thickness and yield.
    pub fn fold_load_n(&self) -> Result<f64, String> {
        mean_fold_force(
            self.rail.outer_width,
            self.rail.outer_height,
            self.rail.wall,
            DP590_YIELD_PA,
        )
    }

    pub fn half_fold_length(&self) -> Result<f64, String> {
        half_fold_length(
            self.rail.outer_width,
            self.rail.outer_height,
            self.rail.wall,
        )
    }

    /// `κ L`, the shortening the formula allows before the folds pack. Not enforced on the springs.
    pub fn effective_stroke(&self) -> f64 {
        AJ1984_KAPPA * self.rail.length
    }

    /// `Pm * κ L`. Rigid-plastic work of the formula, not a result of a sim run.
    pub fn rigid_plastic_energy_j(&self) -> Result<f64, String> {
        Ok(self.fold_load_n()? * self.effective_stroke())
    }

    /// True when `C/t` is in the band the symmetric mode was written for.
    pub fn in_symmetric_band(&self) -> bool {
        let c = 0.5 * (self.rail.outer_width + self.rail.outer_height);
        c / self.rail.wall > SYMMETRIC_MODE_MIN_SIDE_RATIO
    }

    /// The squash rail's layout, with the yield strain set so the plateau is [`Self::fold_load_n`].
    pub fn crash_bsn(&self, speed: f64, gap: f64) -> Result<String, String> {
        if !speed.is_finite() || !gap.is_finite() || gap <= 0.0 {
            return Err("speed must be finite and the wall gap must be finite and > 0".into());
        }
        let pm = self.fold_load_n()?;
        let area = self.rail.area();
        let k = self.rail.longeron_stiffness();
        let c = self.rail.longeron_damping();
        let yield_strain = pm / (STEEL_YOUNG_PA * area);
        let m = self.rail.mass_kg() / 8.0;
        if ![k, c, yield_strain, m]
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
        {
            return Err("the folded rail's beam numbers are not finite and > 0".into());
        }
        let pts: Vec<SectionPoint> = self
            .profile
            .outer
            .iter()
            .map(|p| SectionPoint {
                z: p.x,
                y: p.y,
                s: 0.0,
            })
            .collect();
        write_axial_bsn(
            &AxialSpec {
                material: "fold",
                k,
                c,
                yield_strain,
                extrusion: self.rail.length,
                clearance: self.rail.ground_clearance,
                mass: m,
                speed,
                gap,
            },
            &pts,
        )
    }
}

#[derive(Clone, Copy)]
struct AxialSpec<'a> {
    material: &'a str,
    k: f64,
    c: f64,
    yield_strain: f64,
    extrusion: f64,
    clearance: f64,
    mass: f64,
    speed: f64,
    gap: f64,
}

fn write_axial_bsn(spec: &AxialSpec<'_>, section: &[SectionPoint]) -> Result<String, String> {
    let AxialSpec {
        material,
        k,
        c,
        yield_strain,
        extrusion,
        clearance,
        mass,
        speed,
        gap,
    } = *spec;
    let n = section.len();
    let mut s = format!(
        "bsn 1\nmaterial {material} stiffness {k} damping {c} yield_strain {yield_strain}\n"
    );
    let mut id = 0u32;
    for end in 0..2 {
        let x = end as f64 * extrusion;
        for p in section {
            let y = p.y + clearance;
            let z = p.z;
            s.push_str(&format!("node {id} {x} {y} {z} mass {mass}\n"));
            id += 1;
        }
    }
    for i in 0..n {
        s.push_str(&format!("beam {i} {} {material}\n", i + n));
    }
    s.push_str("group body");
    for i in 0..(n * 2) {
        s.push_str(&format!(" {i}"));
    }
    s.push('\n');
    s.push_str(&format!("velocity body {speed} 0 0\n"));
    let wall = extrusion + gap;
    s.push_str(&format!("plane {wall} 0 0 -1 0 0\n"));
    Ok(s)
}

fn sharp_sheet(rail: &CrashRail, mid: &[Point2; 4]) -> Result<(SheetFold, Pose2), String> {
    let mut bends = Vec::with_capacity(3);
    for i in 0..3 {
        let flange = dist(mid[i], mid[i + 1]);
        let angle = turn(mid[i], mid[i + 1], mid[(i + 2) % 4]);
        if !flange.is_finite() || flange <= 0.0 || !angle.is_finite() {
            return Err("the solved section did not give a finite fold".into());
        }
        bends.push(Bend {
            flange,
            angle,
            inner_radius: 0.0,
        });
    }
    let tail = dist(mid[3], mid[0]);
    let sheet = SheetFold {
        thickness: rail.wall,
        k_factor: 0.0,
        bends,
        tail,
    };
    sheet.check()?;
    // Four corners of a rectangle, each a left turn near a right angle. A solved
    // sketch that is not that rectangle is refused rather than folded anyway.
    for (i, corner) in corner_turns(mid).iter().enumerate() {
        let off = (corner - std::f64::consts::FRAC_PI_2).abs();
        if off > 1.0e-6 {
            return Err(format!(
                "corner {i} turns by {corner} rad, not a right angle of the rail section"
            ));
        }
    }
    let along = (mid[1].x - mid[0].x, mid[1].y - mid[0].y);
    let pose = Pose2 {
        z: mid[0].x,
        y: mid[0].y,
        dir_z: along.0,
        dir_y: along.1,
    };
    Ok((sheet, pose))
}

fn filleted_sheet(rail: &CrashRail, profile: &TubeProfile) -> Result<(SheetFold, Pose2), String> {
    let half = 0.5 * rail.wall;
    let mut mids = Vec::with_capacity(8);
    for i in 0..4 {
        let here = &profile.outer_arcs[i];
        let next = &profile.outer_arcs[(i + 1) % 4];
        mids.push(toward_center(here.end, here.center, half));
        mids.push(toward_center(next.start, next.center, half));
    }
    // Pairs are (end of this corner, start of the next): the straight between fillets.
    let mut bends = Vec::with_capacity(4);
    for i in 0..4 {
        let a = mids[i * 2];
        let b = mids[i * 2 + 1];
        let flange = dist(a, b);
        if !flange.is_finite() || flange <= 0.0 {
            return Err("a filleted side did not give a finite straight".into());
        }
        bends.push(Bend {
            flange,
            angle: std::f64::consts::FRAC_PI_2,
            inner_radius: rail.fillet - rail.wall,
        });
    }
    let sheet = SheetFold {
        thickness: rail.wall,
        k_factor: 0.5,
        bends,
        tail: 0.0,
    };
    sheet.check()?;
    let start = mids[0];
    let next = mids[1];
    let pose = Pose2 {
        z: start.x,
        y: start.y,
        dir_z: next.x - start.x,
        dir_y: next.y - start.y,
    };
    Ok((sheet, pose))
}

fn toward_center(point: Point2, center: Point2, distance: f64) -> Point2 {
    let dx = center.x - point.x;
    let dy = center.y - point.y;
    let len = dx.hypot(dy);
    Point2::new(point.x + dx / len * distance, point.y + dy / len * distance)
}

fn dist(a: Point2, b: Point2) -> f64 {
    (b.x - a.x).hypot(b.y - a.y)
}

fn turn(a: Point2, b: Point2, c: Point2) -> f64 {
    let v1z = b.x - a.x;
    let v1y = b.y - a.y;
    let v2z = c.x - b.x;
    let v2y = c.y - b.y;
    let cross = v1z * v2y - v1y * v2z;
    let dot = v1z * v2z + v1y * v2y;
    cross.atan2(dot)
}

fn corner_turns(mid: &[Point2; 4]) -> [f64; 4] {
    std::array::from_fn(|i| turn(mid[i], mid[(i + 1) % 4], mid[(i + 2) % 4]))
}

fn rot(z: f64, y: f64, ang: f64) -> (f64, f64) {
    let (s, c) = ang.sin_cos();
    (z * c - y * s, z * s + y * c)
}
