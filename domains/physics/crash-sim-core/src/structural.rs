//! Geometry-driven 6-DOF co-rotational structural crash solver (`VehicleGeometrySpec`).
//!
//! Preserves the legacy 48-node lattice and `diagnostic.rs` unchanged as regression baselines,
//! while providing a first-principles structural model parameterized strictly from physical
//! vehicle specifications (dimensions, box-rail cross-sections, steel grades, engine-bay
//! geometry, powertrain mass/dimensions, realistic CG <= 0.60 m, and wheel offsets).
//!
//! Constitutive physics:
//! - Abramowicz-Jones progressive axial rail folding (`cad::fold::mean_fold_force`, `kappa = 0.73`).
//! - Initial local-buckling trigger peak + smooth softening onto the folding plateau + densification.
//! - Cowper-Symonds strain-rate sensitivity `(D, p)` during active plastic loading.
//! - Elastic-plastic hysteretic unloading along true axial stiffness `E A / L_0`.
//! - Ductile tensile fracture above `fracture_strain`.
//! - Co-rotational 6-DOF Euler-Bernoulli bending + torsion with plastic moment hinges (`M_p`).
//! - Unilateral powertrain-to-firewall bulkhead & occupant-cell contact derived from bay geometry.
//! - Explicit velocity-Verlet (central-difference) time integration with full energy accounting.

use crate::cad::{
    half_fold_length, mean_fold_force, AJ1984_KAPPA, DP590_TENSILE_PA, DP590_YIELD_PA,
    STEEL_DENSITY, STEEL_YOUNG_PA,
};
pub use crate::structural_shell::{
    run_vehicle_crash_shell, ShellVehicleEval, VehicleShellConfig, VehicleShellSim,
};
use crate::cora::{score_iso18571, CoraConfig, CoraScore};
use crate::pulse::{cfc_filter, delta_v, duration, olc, peak};
use crate::reference::{load_meta, load_pulse, resample_at, Pulse};
use crate::Vec3;
use foundation::quat::DQuat;
use std::path::Path;

/// Steel constitutive specification for structural box rails and body-in-white.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SteelGrade {
    pub name: &'static str,
    pub youngs_modulus_pa: f64,
    pub poissons_ratio: f64,
    pub yield_stress_pa: f64,
    pub uts_pa: f64,
    pub density_kg_m3: f64,
    /// Cowper-Symonds reference strain rate `D` (s^-1).
    pub cowper_symonds_d: f64,
    /// Cowper-Symonds exponent `p`.
    pub cowper_symonds_p: f64,
    /// Ductile tensile fracture strain.
    pub fracture_strain: f64,
    /// Tangent hardening modulus for cabin/solid bilinear plasticity (Pa).
    pub hardening_modulus_pa: f64,
    /// Abramowicz-Jones effective folding lock-up strain (`kappa = 0.73`).
    pub densification_kappa: f64,
}

impl SteelGrade {
    /// Dual-Phase DP590 automotive structural steel (`365 MPa` yield, `620 MPa` UTS).
    pub fn dp590() -> Self {
        Self {
            name: "DP590",
            youngs_modulus_pa: STEEL_YOUNG_PA,
            poissons_ratio: 0.30,
            yield_stress_pa: DP590_YIELD_PA,
            uts_pa: DP590_TENSILE_PA,
            density_kg_m3: STEEL_DENSITY,
            cowper_symonds_d: 6844.0,
            cowper_symonds_p: 3.91,
            fracture_strain: 0.22,
            hardening_modulus_pa: 1.5e9,
            densification_kappa: AJ1984_KAPPA,
        }
    }

    /// HSLA 340 automotive frame / subframe steel (`340 MPa` yield, `440 MPa` UTS).
    pub fn hsla340() -> Self {
        Self {
            name: "HSLA340",
            youngs_modulus_pa: STEEL_YOUNG_PA,
            poissons_ratio: 0.30,
            yield_stress_pa: 340.0e6,
            uts_pa: 440.0e6,
            density_kg_m3: STEEL_DENSITY,
            cowper_symonds_d: 6844.0,
            cowper_symonds_p: 3.91,
            fracture_strain: 0.24,
            hardening_modulus_pa: 1.2e9,
            densification_kappa: AJ1984_KAPPA,
        }
    }

    /// Mild structural steel (`250 MPa` yield, `390 MPa` UTS, Abramowicz-Jones mild `D=40.4, p=5`).
    pub fn mild_steel() -> Self {
        Self {
            name: "MildSteel",
            youngs_modulus_pa: STEEL_YOUNG_PA,
            poissons_ratio: 0.30,
            yield_stress_pa: 250.0e6,
            uts_pa: 390.0e6,
            density_kg_m3: STEEL_DENSITY,
            cowper_symonds_d: 40.4,
            cowper_symonds_p: 5.0,
            fracture_strain: 0.28,
            hardening_modulus_pa: 1.0e9,
            densification_kappa: AJ1984_KAPPA,
        }
    }

    /// Effective plastic flow stress `(sigma_y + sigma_u) / 2` (Abramowicz-Jones work-hardened flow).
    #[inline]
    pub fn flow_stress_pa(&self) -> f64 {
        0.5 * (self.yield_stress_pa + self.uts_pa)
    }

    #[inline]
    pub fn shear_modulus_pa(&self) -> f64 {
        self.youngs_modulus_pa / (2.0 * (1.0 + self.poissons_ratio))
    }
}

/// Thin-walled rectangular box rail cross-section (`width_mm x height_mm x wall_t_mm`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxRailSection {
    pub width_mm: f64,
    pub height_mm: f64,
    pub wall_t_mm: f64,
    pub steel: SteelGrade,
}

impl BoxRailSection {
    pub fn new(width_mm: f64, height_mm: f64, wall_t_mm: f64, steel: SteelGrade) -> Self {
        Self {
            width_mm,
            height_mm,
            wall_t_mm,
            steel,
        }
    }

    /// Reference `60 x 50 x 1.5 mm` DP590 box rail section for single-column validation.
    pub fn reference_60x50x1_5_dp590() -> Self {
        Self::new(60.0, 50.0, 1.5, SteelGrade::dp590())
    }

    #[inline]
    pub fn width_m(&self) -> f64 {
        self.width_mm * 1.0e-3
    }

    #[inline]
    pub fn height_m(&self) -> f64 {
        self.height_mm * 1.0e-3
    }

    #[inline]
    pub fn wall_t_m(&self) -> f64 {
        self.wall_t_mm * 1.0e-3
    }

    #[inline]
    pub fn area_m2(&self) -> f64 {
        let w = self.width_m();
        let h = self.height_m();
        let t = self.wall_t_m();
        let wi = (w - 2.0 * t).max(0.0);
        let hi = (h - 2.0 * t).max(0.0);
        w * h - wi * hi
    }

    /// Second moment of area about local Y (bending in horizontal XZ plane), m^4.
    #[inline]
    pub fn second_moment_y_m4(&self) -> f64 {
        let w = self.width_m();
        let h = self.height_m();
        let t = self.wall_t_m();
        let wi = (w - 2.0 * t).max(0.0);
        let hi = (h - 2.0 * t).max(0.0);
        (h * w.powi(3) - hi * wi.powi(3)) / 12.0
    }

    /// Second moment of area about local Z (bending in vertical XY plane), m^4.
    #[inline]
    pub fn second_moment_z_m4(&self) -> f64 {
        let w = self.width_m();
        let h = self.height_m();
        let t = self.wall_t_m();
        let wi = (w - 2.0 * t).max(0.0);
        let hi = (h - 2.0 * t).max(0.0);
        (w * h.powi(3) - wi * hi.powi(3)) / 12.0
    }

    /// Closed thin-walled Bredt torsional constant J, m^4.
    #[inline]
    pub fn torsional_j_m4(&self) -> f64 {
        let w = self.width_m();
        let h = self.height_m();
        let t = self.wall_t_m();
        let wm = (w - t).max(1.0e-6);
        let hm = (h - t).max(1.0e-6);
        2.0 * t * wm * wm * hm * hm / (wm + hm)
    }

    /// Plastic section modulus about local Y, m^3.
    #[inline]
    pub fn plastic_modulus_y_m3(&self) -> f64 {
        let w = self.width_m();
        let h = self.height_m();
        let t = self.wall_t_m();
        let wi = (w - 2.0 * t).max(0.0);
        let hi = (h - 2.0 * t).max(0.0);
        0.25 * (h * w * w - hi * wi * wi)
    }

    /// Plastic section modulus about local Z, m^3.
    #[inline]
    pub fn plastic_modulus_z_m3(&self) -> f64 {
        let w = self.width_m();
        let h = self.height_m();
        let t = self.wall_t_m();
        let wi = (w - 2.0 * t).max(0.0);
        let hi = (h - 2.0 * t).max(0.0);
        0.25 * (w * h * h - wi * hi * hi)
    }

    #[inline]
    pub fn plastic_moment_y_nm(&self) -> f64 {
        self.plastic_modulus_y_m3() * self.steel.yield_stress_pa
    }

    #[inline]
    pub fn plastic_moment_z_nm(&self) -> f64 {
        self.plastic_modulus_z_m3() * self.steel.yield_stress_pa
    }

    #[inline]
    pub fn mass_per_meter_kg(&self) -> f64 {
        self.area_m2() * self.steel.density_kg_m3
    }

    #[inline]
    pub fn squash_force_n(&self) -> f64 {
        self.steel.yield_stress_pa * self.area_m2()
    }

    /// Abramowicz-Jones static mean progressive folding force (N) using `cad::fold::mean_fold_force`.
    pub fn aj_mean_crush_force_n(&self) -> Result<f64, String> {
        mean_fold_force(
            self.width_m(),
            self.height_m(),
            self.wall_t_m(),
            self.steel.flow_stress_pa(),
        )
    }

    /// Abramowicz-Jones half-fold wavelength `H` (m) using `cad::fold::half_fold_length`.
    pub fn aj_half_fold_length_m(&self) -> Result<f64, String> {
        half_fold_length(self.width_m(), self.height_m(), self.wall_t_m())
    }
}

/// Front-bay powertrain lump specification (omitted on EVs without front engine).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PowertrainSpec {
    pub mass_kg: f64,
    /// Longitudinal block + transaxle length (m).
    pub length_m: f64,
    /// Gap from front bumper outer face to front face of radiator/engine block (m).
    pub front_gap_from_bumper_m: f64,
    /// Powertrain center-of-gravity height above ground (m).
    pub cg_height_m: f64,
    /// Aggregate elastic stiffness of 3D engine mounts (N/m).
    pub mount_stiffness_n_m: f64,
    /// Engine-mount shear/yield force threshold per mount (N).
    pub mount_yield_force_n: f64,
    /// Bulkhead/firewall unilateral contact stiffness when block bottoms against firewall (N/m).
    pub firewall_stiffness_n_m: f64,
    /// Plastic collapse force of the firewall/toe-pan bulkhead under powertrain intrusion (N).
    pub firewall_yield_force_n: f64,
}

/// Purely physical vehicle specification — zero per-vehicle tuned pulse constants.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleGeometrySpec {
    pub name: String,
    pub curb_mass_kg: f64,
    pub wheelbase_m: f64,
    pub track_width_m: f64,
    pub overall_length_m: f64,
    pub overall_width_m: f64,
    /// Front bumper to front axle centerline (m).
    pub front_overhang_m: f64,
    /// Distance from front bumper outer face to firewall bulkhead plane (m).
    pub engine_bay_length_m: f64,
    /// Distance from front bumper outer face to firewall along main crush rails (m).
    pub bumper_to_rail_crush_m: f64,
    /// Longitudinal CG distance behind front axle centerline (m).
    pub cg_behind_front_axle_m: f64,
    /// Vertical CG height above ground (m, realistic passenger car <= 0.60 m).
    pub cg_height_m: f64,
    pub wheel_radius_m: f64,
    pub wheel_mass_kg: f64,
    /// Longitudinal distance from front bumper outer face to leading tyre contact edge (m).
    pub wheel_contact_offset_m: f64,
    /// Sacrificial front crash-box length ahead of primary longitudinal rails (m).
    pub crash_box_length_m: f64,
    pub crash_box_section: BoxRailSection,
    pub rail_section: BoxRailSection,
    pub subframe_section: BoxRailSection,
    pub apron_section: BoxRailSection,
    pub cabin_sill_section: BoxRailSection,
    pub powertrain: Option<PowertrainSpec>,
}

impl VehicleGeometrySpec {
    /// Derived clearance between rear of powertrain block and firewall bulkhead (m).
    /// Returns `None` for vehicles without a front powertrain (e.g. EV).
    pub fn firewall_clearance_m(&self) -> Option<f64> {
        self.powertrain
            .map(|pt| self.engine_bay_length_m - (pt.front_gap_from_bumper_m + pt.length_m))
    }

    pub fn rear_overhang_m(&self) -> f64 {
        self.overall_length_m - self.wheelbase_m - self.front_overhang_m
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.curb_mass_kg.is_finite() || self.curb_mass_kg <= 0.0 {
            return Err("curb_mass_kg must be finite and > 0".into());
        }
        if !self.cg_height_m.is_finite() || self.cg_height_m <= 0.05 || self.cg_height_m > 0.60 {
            return Err(format!(
                "cg_height_m {:.3} must be in (0.05, 0.60] m",
                self.cg_height_m
            ));
        }
        if self.bumper_to_rail_crush_m <= self.crash_box_length_m {
            return Err("bumper_to_rail_crush_m must exceed crash_box_length_m".into());
        }
        if self.rear_overhang_m() <= 0.1 {
            return Err("rear_overhang_m must be > 0.1 m".into());
        }
        if let Some(clr) = self.firewall_clearance_m() {
            if clr <= 0.02 {
                return Err(format!(
                    "derived firewall_clearance_m {clr:.4} m is too small/negative"
                ));
            }
        }
        self.crash_box_section.aj_mean_crush_force_n()?;
        self.rail_section.aj_mean_crush_force_n()?;
        self.subframe_section.aj_mean_crush_force_n()?;
        self.apron_section.aj_mean_crush_force_n()?;
        Ok(())
    }

    /// 2012 Hyundai Accent GLS 4-dr Sedan (NHTSA Test 7504 geometry & mass spec).
    pub fn hyundai_accent_2012() -> Self {
        let front_overhang_m = 0.819;
        let wheel_radius_m = 0.3003; // P175/70R14
        Self {
            name: "2012 Hyundai Accent GLS (Test A)".to_string(),
            curb_mass_kg: 1330.0,
            wheelbase_m: 2.568,
            track_width_m: 1.5085,
            overall_length_m: 4.364,
            overall_width_m: 1.688,
            front_overhang_m,
            // Front overhang (0.819 m) + axle-to-firewall bulkhead offset (0.181 m).
            engine_bay_length_m: front_overhang_m + 0.181,
            bumper_to_rail_crush_m: front_overhang_m + 0.081,
            cg_behind_front_axle_m: 1.083,
            cg_height_m: 0.53,
            wheel_radius_m,
            wheel_mass_kg: 18.0,
            wheel_contact_offset_m: (front_overhang_m - wheel_radius_m).max(0.05),
            crash_box_length_m: 0.14,
            crash_box_section: BoxRailSection::new(55.0, 55.0, 1.4, SteelGrade::hsla340()),
            rail_section: BoxRailSection::new(60.0, 80.0, 1.8, SteelGrade::dp590()),
            subframe_section: BoxRailSection::new(50.0, 45.0, 1.5, SteelGrade::hsla340()),
            apron_section: BoxRailSection::new(45.0, 35.0, 1.2, SteelGrade::hsla340()),
            cabin_sill_section: BoxRailSection::new(90.0, 110.0, 2.2, SteelGrade::dp590()),
            powertrain: Some(PowertrainSpec {
                mass_kg: 172.0,
                length_m: 0.58,
                front_gap_from_bumper_m: 0.12,
                cg_height_m: 0.48,
                mount_stiffness_n_m: 1.8e5,
                mount_yield_force_n: 9000.0,
                firewall_stiffness_n_m: 1.5e7,
                firewall_yield_force_n: 140_000.0,
            }),
        }
    }

    /// 2012 Kia Rio LX 4-dr Sedan (held-out Test B, NHTSA Test 7751 geometry & mass spec).
    /// Uses Rio's own wheelbase, front overhang (0.799 m -> shorter bay & derived clearance),
    /// mass (1377 kg), CG (1.129 m), track (1.5227 m), and tyre radius (0.3108 m).
    pub fn kia_rio_2012() -> Self {
        let front_overhang_m = 0.799;
        let wheel_radius_m = 0.3108; // P185/65R15
        Self {
            name: "2012 Kia Rio LX (Test B held-out)".to_string(),
            curb_mass_kg: 1377.0,
            wheelbase_m: 2.570,
            track_width_m: 1.5227,
            overall_length_m: 4.364,
            overall_width_m: 1.709,
            front_overhang_m,
            // Derived directly from Rio's 0.799 m front overhang (+0.181 m axle-to-firewall).
            engine_bay_length_m: front_overhang_m + 0.181,
            bumper_to_rail_crush_m: front_overhang_m + 0.081,
            cg_behind_front_axle_m: 1.129,
            cg_height_m: 0.535,
            wheel_radius_m,
            wheel_mass_kg: 19.0,
            wheel_contact_offset_m: (front_overhang_m - wheel_radius_m).max(0.05),
            crash_box_length_m: 0.14,
            crash_box_section: BoxRailSection::new(55.0, 55.0, 1.4, SteelGrade::hsla340()),
            rail_section: BoxRailSection::new(60.0, 80.0, 1.8, SteelGrade::dp590()),
            subframe_section: BoxRailSection::new(50.0, 45.0, 1.5, SteelGrade::hsla340()),
            apron_section: BoxRailSection::new(45.0, 35.0, 1.2, SteelGrade::hsla340()),
            cabin_sill_section: BoxRailSection::new(90.0, 110.0, 2.2, SteelGrade::dp590()),
            powertrain: Some(PowertrainSpec {
                mass_kg: 172.0,
                length_m: 0.58,
                front_gap_from_bumper_m: 0.12,
                cg_height_m: 0.48,
                mount_stiffness_n_m: 1.8e5,
                mount_yield_force_n: 9000.0,
                firewall_stiffness_n_m: 1.5e7,
                firewall_yield_force_n: 140_000.0,
            }),
        }
    }

    /// Blind Electric Sedan (no front powertrain lump; underfloor battery mass lowers CG to 0.46 m).
    pub fn blind_ev_sedan() -> Self {
        let front_overhang_m = 0.840;
        let wheel_radius_m = 0.330;
        Self {
            name: "Blind EV Sedan (No Front Powertrain)".to_string(),
            curb_mass_kg: 1550.0,
            wheelbase_m: 2.750,
            track_width_m: 1.560,
            overall_length_m: 4.550,
            overall_width_m: 1.820,
            front_overhang_m,
            engine_bay_length_m: front_overhang_m + 0.180,
            bumper_to_rail_crush_m: front_overhang_m + 0.080,
            cg_behind_front_axle_m: 1.350,
            cg_height_m: 0.46,
            wheel_radius_m,
            wheel_mass_kg: 22.0,
            wheel_contact_offset_m: (front_overhang_m - wheel_radius_m).max(0.05),
            crash_box_length_m: 0.16,
            crash_box_section: BoxRailSection::new(60.0, 60.0, 1.5, SteelGrade::hsla340()),
            rail_section: BoxRailSection::new(65.0, 85.0, 1.9, SteelGrade::dp590()),
            subframe_section: BoxRailSection::new(50.0, 45.0, 1.5, SteelGrade::hsla340()),
            apron_section: BoxRailSection::new(45.0, 40.0, 1.3, SteelGrade::hsla340()),
            cabin_sill_section: BoxRailSection::new(100.0, 120.0, 2.5, SteelGrade::dp590()),
            powertrain: None,
        }
    }
}

/// Configuration for the structural solver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StructuralSolverConfig {
    /// Explicit velocity-Verlet timestep `h` (s).
    pub dt_s: f64,
    /// Total simulated duration (s).
    pub duration_s: f64,
    /// Number of serial sub-elements per main crush rail (4 baseline, 8 for h -> h/2 refinement).
    pub n_rail_segs: usize,
    /// Enable plastic folding/yielding, rate effects, and hysteretic unloading.
    /// Set `false` for zero-plasticity elastic negative control.
    pub plasticity_enabled: bool,
    /// Enable Cowper-Symonds strain-rate sensitivity `(D, p)`.
    pub rate_sensitivity_enabled: bool,
    /// Enable ductile tensile fracture.
    pub fracture_enabled: bool,
    /// Structural Rayleigh-like axial damping ratio (0.0 for pure elastic negative control).
    pub damping_ratio: f64,
    /// Gravity acceleration (m/s^2, downward -Y).
    pub gravity: f64,
    /// Rigid barrier penalty stiffness (N/m).
    pub wall_stiffness_n_m: f64,
}

impl Default for StructuralSolverConfig {
    fn default() -> Self {
        Self {
            dt_s: 1.0e-5,
            duration_s: 0.22,
            n_rail_segs: 4,
            plasticity_enabled: true,
            rate_sensitivity_enabled: true,
            fracture_enabled: true,
            damping_ratio: 0.005,
            gravity: 9.81,
            wall_stiffness_n_m: 4.0e7,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructuralBeamKind {
    /// Thin-walled axial crush member governed by Abramowicz-Jones folding + densification.
    CrushRail,
    /// Structural cabin / crossmember / sill 6-DOF elastic-plastic beam.
    CabinFrame,
    /// Compliant powertrain mount.
    EngineMount,
}

#[derive(Debug, Clone)]
pub struct StructuralNode {
    pub pos: Vec3,
    pub vel: Vec3,
    pub rot: DQuat,
    pub omega: Vec3,
    pub mass: f64,
    pub inertia: f64,
    pub wall_contactable: bool,
}

#[derive(Debug, Clone)]
pub struct StructuralBeam {
    pub a: usize,
    pub b: usize,
    pub kind: StructuralBeamKind,
    pub rest_len: f64,
    pub area: f64,
    pub iy: f64,
    pub iz: f64,
    pub j_torsion: f64,
    pub youngs_modulus: f64,
    pub shear_modulus: f64,
    pub yield_stress: f64,
    pub pm_stat: f64,
    pub p_peak_stat: f64,
    pub mp_y: f64,
    pub mp_z: f64,
    pub kappa: f64,
    pub cs_d: f64,
    pub cs_p: f64,
    pub fracture_strain: f64,
    pub hardening_modulus: f64,
    pub damping_c: f64,
    pub ref_local_y: Vec3,
    pub q_e0: DQuat,
    pub eps_p_comp: f64,
    pub eps_p_tens: f64,
    pub max_eps_comp: f64,
    pub bend_p_a: Vec3,
    pub bend_p_b: Vec3,
    pub fractured: bool,
    pub last_axial_force: f64,
    pub last_bend_energy: f64,
}

#[derive(Debug, Clone)]
struct WheelUnit {
    node: usize,
    mounts: Vec<usize>,
    radius: f64,
    rest_len: f64,
    k_susp: f64,
    c_susp: f64,
    k_wishbone: f64,
    mount_local_offsets: Vec<Vec3>,
}

#[derive(Debug, Clone)]
struct PowertrainUnit {
    node: usize,
    firewall_nodes: Vec<usize>,
    half_len: f64,
    firewall_stiffness: f64,
    firewall_yield_force: f64,
    firewall_pen_p: f64,
    front_crush_pen_p: f64,
}

/// Complete simulation state and audit ledger for the geometry-driven structural solver.
#[derive(Debug, Clone)]
pub struct StructuralSim {
    pub cfg: StructuralSolverConfig,
    pub nodes: Vec<StructuralNode>,
    pub beams: Vec<StructuralBeam>,
    wheels: Vec<WheelUnit>,
    powertrain: Option<PowertrainUnit>,
    pub sensor_nodes: Vec<usize>,
    pub front_nodes: Vec<usize>,
    pub rear_nodes: Vec<usize>,
    pub firewall_nodes: Vec<usize>,
    pub wall_x: f64,
    pub time_s: f64,
    // Energy ledger
    pub initial_total_e_j: f64,
    pub initial_ke_j: f64,
    pub plastic_loss_j: f64,
    pub damping_loss_j: f64,
    pub max_abs_energy_residual_j: f64,
    pub max_firewall_contact_force_n: f64,
    pub ground_contacts_in_window: usize,
    // Pre-allocated scratch buffers for zero-allocation Verlet stepping
    forces: Vec<Vec3>,
    torques: Vec<Vec3>,
    vel_half: Vec<Vec3>,
    omega_half: Vec<Vec3>,
    roll_pos: Vec<Vec3>,
    roll_vel: Vec<Vec3>,
    roll_rot: Vec<DQuat>,
    roll_omega: Vec<Vec3>,
}

#[inline]
fn dquat_finite(q: DQuat) -> bool {
    q.w.is_finite() && q.x.is_finite() && q.y.is_finite() && q.z.is_finite()
}

/// Summary metrics for a structural crash simulation run.
#[derive(Debug, Clone)]
pub struct StructuralEval {
    pub label: String,
    pub total_mass_kg: f64,
    pub cg_height_m: f64,
    pub cg_behind_front_axle_m: f64,
    pub derived_firewall_clearance_m: Option<f64>,
    pub initial_ke_j: f64,
    pub final_ke_j: f64,
    pub rebound_speed_mps: f64,
    pub static_crush_m: f64,
    pub max_dynamic_crush_m: f64,
    pub sim_dv_mps: f64,
    pub sim_peak_accel_mps2: f64,
    pub sim_peak_time_s: f64,
    pub sim_dur_s: f64,
    pub sim_olc_mps2: f64,
    pub plastic_loss_j: f64,
    pub damping_loss_j: f64,
    pub numerical_energy_defect_j: f64,
    pub max_rel_energy_residual: f64,
    pub max_firewall_contact_force_n: f64,
    pub ground_contacts_in_window: usize,
    pub fractured_beams: usize,
    pub cora: Option<CoraScore>,
    pub ref_dv_mps: Option<f64>,
    pub ref_peak_accel_mps2: Option<f64>,
    pub ref_static_crush_m: Option<f64>,
    pub ref_dur_s: Option<f64>,
    pub ref_olc_mps2: Option<f64>,
}

/// Result of a single box-rail axial crush test (Negative Control b).
#[derive(Debug, Clone)]
pub struct SingleRailEval {
    pub section_desc: String,
    pub theoretical_aj_mean_force_n: f64,
    pub theoretical_half_fold_m: f64,
    pub simulated_plateau_mean_force_n: f64,
    pub plateau_rel_err: f64,
    pub pre_densification_force_n: f64,
    pub post_densification_force_n: f64,
    pub densification_rise_ratio: f64,
    pub max_crush_strain: f64,
    pub max_rel_energy_residual: f64,
}

fn beam_ref_local_y(dir: Vec3) -> Vec3 {
    let up = if dir.y.abs() < 0.9 {
        Vec3::new(0.0, 1.0, 0.0)
    } else {
        Vec3::new(0.0, 0.0, 1.0)
    };
    let z = dir.cross(up).normalize();
    z.cross(dir).normalize()
}

fn quat_from_triad(e1: Vec3, e2: Vec3, e3: Vec3) -> DQuat {
    let m = foundation::mat::DMat3::from_cols(e1, e2, e3);
    DQuat::from_mat3(m)
}

impl StructuralSim {
    /// Builds a single longitudinal box-rail column impacting a rigid wall at `speed_mps`.
    /// Uses the exact same 6-DOF co-rotational beam constitutive solver as full vehicles.
    pub fn single_rail(
        section: BoxRailSection,
        length_m: f64,
        n_segs: usize,
        backing_mass_kg: f64,
        speed_mps: f64,
        cfg: StructuralSolverConfig,
    ) -> Result<Self, String> {
        if n_segs == 0
            || !length_m.is_finite()
            || length_m <= 0.0
            || !backing_mass_kg.is_finite()
            || backing_mass_kg <= 0.0
            || !speed_mps.is_finite()
            || !cfg.dt_s.is_finite()
            || cfg.dt_s <= 0.0
        {
            return Err("invalid single_rail parameters".into());
        }
        let pm = section.aj_mean_crush_force_n()?;
        let seg_len = length_m / (n_segs as f64);
        let rail_mass = section.mass_per_meter_kg() * length_m;
        let seg_node_mass = (rail_mass / (n_segs as f64)).max(0.25);

        let mut nodes = Vec::with_capacity(n_segs + 1);
        for i in 0..=n_segs {
            let x = (i as f64) * seg_len;
            let mass = if i == 0 {
                backing_mass_kg + 0.5 * seg_node_mass
            } else if i == n_segs {
                0.5 * seg_node_mass
            } else {
                seg_node_mass
            };
            let inertia = (mass * seg_len * seg_len / 6.0).max(0.05);
            nodes.push(StructuralNode {
                pos: Vec3::new(x, 0.5, 0.0),
                vel: Vec3::new(speed_mps, 0.0, 0.0),
                rot: DQuat::IDENTITY,
                omega: Vec3::ZERO,
                mass,
                inertia,
                wall_contactable: i == n_segs,
            });
        }

        let mut beams = Vec::with_capacity(n_segs);
        for i in 0..n_segs {
            // Tiny progressive trigger offset (0% at front tip -> +2% at rear) so folds initiate
            // physically from the impact face rather than simultaneously across identical segments.
            let front_idx = n_segs - 1 - i;
            let trigger_scale = 1.0 + 0.005 * (front_idx as f64);
            let mut b = Self::make_beam(
                i,
                i + 1,
                StructuralBeamKind::CrushRail,
                &nodes,
                section,
                pm,
                trigger_scale,
                cfg.damping_ratio,
            );
            b.p_peak_stat = (pm * 1.35 * trigger_scale).min(section.squash_force_n());
            beams.push(b);
        }

        let n_nodes = nodes.len();
        let mut sim = Self {
            cfg,
            nodes,
            beams,
            wheels: Vec::new(),
            powertrain: None,
            sensor_nodes: vec![0],
            front_nodes: vec![n_segs],
            rear_nodes: vec![0],
            firewall_nodes: vec![0],
            wall_x: length_m + 0.005,
            time_s: 0.0,
            initial_total_e_j: 0.0,
            initial_ke_j: 0.0,
            plastic_loss_j: 0.0,
            damping_loss_j: 0.0,
            max_abs_energy_residual_j: 0.0,
            max_firewall_contact_force_n: 0.0,
            ground_contacts_in_window: 0,
            forces: vec![Vec3::ZERO; n_nodes],
            torques: vec![Vec3::ZERO; n_nodes],
            vel_half: vec![Vec3::ZERO; n_nodes],
            omega_half: vec![Vec3::ZERO; n_nodes],
            roll_pos: vec![Vec3::ZERO; n_nodes],
            roll_vel: vec![Vec3::ZERO; n_nodes],
            roll_rot: vec![DQuat::IDENTITY; n_nodes],
            roll_omega: vec![Vec3::ZERO; n_nodes],
        };
        sim.record_initial_energy();
        Ok(sim)
    }

    /// Builds a complete 3D structural vehicle from `VehicleGeometrySpec` at initial speed `speed_mps`.
    pub fn from_vehicle_spec(
        spec: &VehicleGeometrySpec,
        speed_mps: f64,
        cfg: StructuralSolverConfig,
    ) -> Result<Self, String> {
        spec.validate()?;
        if !speed_mps.is_finite() || !cfg.dt_s.is_finite() || cfg.dt_s <= 0.0 {
            return Err("invalid structural simulation speed or dt_s".into());
        }
        let n_segs = cfg.n_rail_segs.max(2);

        let x_fa = 0.5 * spec.wheelbase_m;
        let x_ra = -0.5 * spec.wheelbase_m;
        let x_bumper = x_fa + spec.front_overhang_m;
        let x_rear = x_ra - spec.rear_overhang_m();
        let x_mid = 0.0;
        let x_fw = x_bumper - spec.engine_bay_length_m;
        let x_cb = x_bumper - spec.crash_box_length_m;

        let z_rail = 0.5 * (spec.track_width_m * 0.62); // main frame rails inside track
        let z_sill = 0.5 * spec.overall_width_m * 0.92;
        let z_apron = 0.5 * spec.overall_width_m * 0.80;
        let z_wheel = 0.5 * spec.track_width_m;

        let y_sill = 0.30_f64;
        let y_rail = 0.44_f64;
        let y_sub = 0.30_f64;
        let y_apron = 0.76_f64;
        let y_roof = 1.42_f64;

        let mut nodes: Vec<StructuralNode> = Vec::new();
        let add_node = |nodes: &mut Vec<StructuralNode>,
                        pos: Vec3,
                        mass: f64,
                        inertia: f64,
                        wall_contactable: bool|
         -> usize {
            let idx = nodes.len();
            nodes.push(StructuralNode {
                pos,
                vel: Vec3::new(speed_mps, 0.0, 0.0),
                rot: DQuat::IDENTITY,
                omega: Vec3::ZERO,
                mass,
                inertia,
                wall_contactable,
            });
            idx
        };

        // Cabin stations: 0=rear, 1=rear_axle, 2=mid, 3=firewall (left/right lower sill & upper roof)
        let cabin_xs = [x_rear, x_ra, x_mid, x_fw];
        let mut sill_l = [0usize; 4];
        let mut sill_r = [0usize; 4];
        let mut roof_l = [0usize; 4];
        let mut roof_r = [0usize; 4];
        for s in 0..4 {
            let x = cabin_xs[s];
            sill_l[s] = add_node(&mut nodes, Vec3::new(x, y_sill, -z_sill), 10.0, 2.0, false);
            sill_r[s] = add_node(&mut nodes, Vec3::new(x, y_sill, z_sill), 10.0, 2.0, false);
            roof_l[s] = add_node(&mut nodes, Vec3::new(x, y_roof, -z_sill * 0.85), 8.0, 1.5, false);
            roof_r[s] = add_node(&mut nodes, Vec3::new(x, y_roof, z_sill * 0.85), 8.0, 1.5, false);
        }
        // Firewall inner rail-attachment nodes (left & right at rail height/width)
        let fw_rail_l = add_node(&mut nodes, Vec3::new(x_fw, y_rail, -z_rail), 12.0, 1.5, false);
        let fw_rail_r = add_node(&mut nodes, Vec3::new(x_fw, y_rail, z_rail), 12.0, 1.5, false);
        let fw_sub_l = add_node(&mut nodes, Vec3::new(x_fw, y_sub, -z_rail), 10.0, 1.2, false);
        let fw_sub_r = add_node(&mut nodes, Vec3::new(x_fw, y_sub, z_rail), 10.0, 1.2, false);
        let fw_apr_l = add_node(&mut nodes, Vec3::new(x_fw, y_apron, -z_apron), 8.0, 1.0, false);
        let fw_apr_r = add_node(&mut nodes, Vec3::new(x_fw, y_apron, z_apron), 8.0, 1.0, false);

        // Front rails subdivided into `n_segs` along [x_fw .. x_cb], plus crash box [x_cb .. x_bumper]
        let mut rail_l = Vec::with_capacity(n_segs + 2);
        let mut rail_r = Vec::with_capacity(n_segs + 2);
        rail_l.push(fw_rail_l);
        rail_r.push(fw_rail_r);

        let rail_len = x_cb - x_fw;
        let rail_seg_mass = (spec.rail_section.mass_per_meter_kg() * rail_len / (n_segs as f64)).max(2.0);
        for k in 1..=n_segs {
            let frac = (k as f64) / (n_segs as f64);
            let x = x_fw + frac * rail_len;
            rail_l.push(add_node(&mut nodes, Vec3::new(x, y_rail, -z_rail), rail_seg_mass, 0.8, false));
            rail_r.push(add_node(&mut nodes, Vec3::new(x, y_rail, z_rail), rail_seg_mass, 0.8, false));
        }
        // Bumper tip nodes (after crash box)
        let cb_mass = (spec.crash_box_section.mass_per_meter_kg() * spec.crash_box_length_m + 4.0).max(3.0);
        let bump_l = add_node(&mut nodes, Vec3::new(x_bumper, y_rail, -z_rail), cb_mass, 0.8, true);
        let bump_r = add_node(&mut nodes, Vec3::new(x_bumper, y_rail, z_rail), cb_mass, 0.8, true);
        rail_l.push(bump_l);
        rail_r.push(bump_r);

        // Subframe cradle: x_fw -> x_cb (split at midpoint for wheel mount)
        let sub_mid_x = 0.5 * (x_fw + x_cb);
        let sub_mid_l = add_node(&mut nodes, Vec3::new(sub_mid_x, y_sub, -z_rail), 6.0, 0.8, false);
        let sub_mid_r = add_node(&mut nodes, Vec3::new(sub_mid_x, y_sub, z_rail), 6.0, 0.8, false);
        let sub_tip_l = add_node(&mut nodes, Vec3::new(x_cb, y_sub, -z_rail), 4.0, 0.6, true);
        let sub_tip_r = add_node(&mut nodes, Vec3::new(x_cb, y_sub, z_rail), 4.0, 0.6, true);

        // Upper apron: x_fw -> x_cb -> x_bumper
        let apr_mid_l = add_node(&mut nodes, Vec3::new(sub_mid_x, y_apron, -z_apron), 4.0, 0.6, false);
        let apr_mid_r = add_node(&mut nodes, Vec3::new(sub_mid_x, y_apron, z_apron), 4.0, 0.6, false);
        let apr_tip_l = add_node(&mut nodes, Vec3::new(x_cb, y_apron, -z_apron), 3.0, 0.5, true);
        let apr_tip_r = add_node(&mut nodes, Vec3::new(x_cb, y_apron, z_apron), 3.0, 0.5, true);

        // 4 Wheels
        let w_fl = add_node(&mut nodes, Vec3::new(x_fa, spec.wheel_radius_m, -z_wheel), spec.wheel_mass_kg, 1.0, true);
        let w_fr = add_node(&mut nodes, Vec3::new(x_fa, spec.wheel_radius_m, z_wheel), spec.wheel_mass_kg, 1.0, true);
        let w_rl = add_node(&mut nodes, Vec3::new(x_ra, spec.wheel_radius_m, -z_wheel), spec.wheel_mass_kg, 1.0, false);
        let w_rr = add_node(&mut nodes, Vec3::new(x_ra, spec.wheel_radius_m, z_wheel), spec.wheel_mass_kg, 1.0, false);

        // Optional Powertrain lump (front face engages radiator/front-stack buffer against wall)
        let pt_node_opt = spec.powertrain.map(|pt| {
            let x_eng = x_bumper - pt.front_gap_from_bumper_m - 0.5 * pt.length_m;
            add_node(&mut nodes, Vec3::new(x_eng, pt.cg_height_m, 0.0), pt.mass_kg, 8.0, false)
        });

        // Solve exact cabin nodal mass distribution so total mass, longitudinal CG, and vertical
        // CG <= 0.60 m match `VehicleGeometrySpec` identically.
        let mut fixed_m = 0.0_f64;
        let mut fixed_mx = 0.0_f64;
        let mut fixed_my = 0.0_f64;
        let first_non_cabin = 16usize; // 4 stations * 4 nodes = 16 cabin nodes
        for n in &nodes[first_non_cabin..] {
            fixed_m += n.mass;
            fixed_mx += n.mass * n.pos.x;
            fixed_my += n.mass * n.pos.y;
        }
        let cab_m = spec.curb_mass_kg - fixed_m;
        if cab_m <= 100.0 {
            return Err(format!("insufficient remaining cabin mass {cab_m:.1} kg"));
        }
        let x_cg_target = x_fa - spec.cg_behind_front_axle_m;
        let target_cab_x = (spec.curb_mass_kg * x_cg_target - fixed_mx) / cab_m;
        let target_cab_y = (spec.curb_mass_kg * spec.cg_height_m - fixed_my) / cab_m;

        // Solve 4-station weights [w0, w1, w2, w3] with positive base weights + shift to hit target_cab_x
        let base_w = [0.16_f64, 0.28, 0.34, 0.22];
        let base_x: f64 = base_w.iter().zip(&cabin_xs).map(|(w, x)| w * x).sum();
        let dx_shift = target_cab_x - base_x;
        // Adjust station 0 (rear) vs station 3 (firewall) cleanly
        let span = cabin_xs[3] - cabin_xs[0];
        let delta_w = (dx_shift / span).clamp(-0.12, 0.12);
        let mut station_w = [
            base_w[0] - delta_w,
            base_w[1],
            base_w[2],
            base_w[3] + delta_w,
        ];
        // Fine correction on station 1 vs station 2 to hit target_cab_x to machine precision
        let cur_x: f64 = station_w.iter().zip(&cabin_xs).map(|(w, x)| w * x).sum();
        let rem_dx = target_cab_x - cur_x;
        let span12 = cabin_xs[2] - cabin_xs[1];
        let d12 = (rem_dx / span12).clamp(-0.15, 0.15);
        station_w[1] -= d12;
        station_w[2] += d12;

        // Vertical split between y_sill and y_roof to hit target_cab_y exactly
        let f_roof = ((target_cab_y - y_sill) / (y_roof - y_sill)).clamp(0.05, 0.45);
        for s in 0..4 {
            let m_st = cab_m * station_w[s];
            let m_sill_each = 0.5 * m_st * (1.0 - f_roof);
            let m_roof_each = 0.5 * m_st * f_roof;
            for &idx in &[sill_l[s], sill_r[s]] {
                nodes[idx].mass = m_sill_each;
                nodes[idx].inertia = (m_sill_each * 0.25).max(1.0);
            }
            for &idx in &[roof_l[s], roof_r[s]] {
                nodes[idx].mass = m_roof_each;
                nodes[idx].inertia = (m_roof_each * 0.25).max(1.0);
            }
        }

        // Build structural beams
        let mut beams: Vec<StructuralBeam> = Vec::new();
        let push_cabin = |beams: &mut Vec<StructuralBeam>, a: usize, b: usize, sec: BoxRailSection| {
            let pm = sec.aj_mean_crush_force_n().unwrap_or(sec.squash_force_n());
            beams.push(Self::make_beam(
                a,
                b,
                StructuralBeamKind::CabinFrame,
                &nodes,
                sec,
                pm,
                1.0,
                cfg.damping_ratio,
            ));
        };

        // Cabin longitudinal sills, roof rails, A/B/C/D pillars, crossmembers & diagonal shear braces
        for s in 0..3 {
            push_cabin(&mut beams, sill_l[s], sill_l[s + 1], spec.cabin_sill_section);
            push_cabin(&mut beams, sill_r[s], sill_r[s + 1], spec.cabin_sill_section);
            push_cabin(&mut beams, roof_l[s], roof_l[s + 1], spec.apron_section);
            push_cabin(&mut beams, roof_r[s], roof_r[s + 1], spec.apron_section);
            // Side shear diagonals
            push_cabin(&mut beams, sill_l[s], roof_l[s + 1], spec.apron_section);
            push_cabin(&mut beams, roof_l[s], sill_l[s + 1], spec.apron_section);
            push_cabin(&mut beams, sill_r[s], roof_r[s + 1], spec.apron_section);
            push_cabin(&mut beams, roof_r[s], sill_r[s + 1], spec.apron_section);
            // Floor X-bracing
            push_cabin(&mut beams, sill_l[s], sill_r[s + 1], spec.subframe_section);
            push_cabin(&mut beams, sill_r[s], sill_l[s + 1], spec.subframe_section);
        }
        for s in 0..4 {
            push_cabin(&mut beams, sill_l[s], sill_r[s], spec.cabin_sill_section);
            push_cabin(&mut beams, roof_l[s], roof_r[s], spec.apron_section);
            push_cabin(&mut beams, sill_l[s], roof_l[s], spec.apron_section);
            push_cabin(&mut beams, sill_r[s], roof_r[s], spec.apron_section);
            push_cabin(&mut beams, sill_l[s], roof_r[s], spec.apron_section);
            push_cabin(&mut beams, sill_r[s], roof_l[s], spec.apron_section);
        }

        // Firewall bulkhead frame tying sills/roof to front rail/subframe/apron roots
        for &(a, b) in &[
            (sill_l[3], fw_rail_l),
            (sill_r[3], fw_rail_r),
            (sill_l[3], fw_sub_l),
            (sill_r[3], fw_sub_r),
            (fw_sub_l, fw_rail_l),
            (fw_sub_r, fw_rail_r),
            (fw_rail_l, fw_apr_l),
            (fw_rail_r, fw_apr_r),
            (fw_apr_l, roof_l[3]),
            (fw_apr_r, roof_r[3]),
            (fw_rail_l, fw_rail_r),
            (fw_sub_l, fw_sub_r),
            (fw_apr_l, fw_apr_r),
            (fw_rail_l, sill_l[2]),
            (fw_rail_r, sill_r[2]),
        ] {
            push_cabin(&mut beams, a, b, spec.cabin_sill_section);
        }

        // Front main longitudinal rails (subdivided into `n_segs` CrushRail elements)
        let pm_rail = spec.rail_section.aj_mean_crush_force_n()?;
        for k in 0..n_segs {
            let front_idx = n_segs - 1 - k;
            let trig = 1.0 + 0.015 * (front_idx as f64);
            beams.push(Self::make_beam(
                rail_l[k],
                rail_l[k + 1],
                StructuralBeamKind::CrushRail,
                &nodes,
                spec.rail_section,
                pm_rail,
                trig,
                cfg.damping_ratio,
            ));
            beams.push(Self::make_beam(
                rail_r[k],
                rail_r[k + 1],
                StructuralBeamKind::CrushRail,
                &nodes,
                spec.rail_section,
                pm_rail,
                trig,
                cfg.damping_ratio,
            ));
        }

        // Crash boxes (front tip stage)
        let pm_cb = spec.crash_box_section.aj_mean_crush_force_n()?;
        beams.push(Self::make_beam(
            rail_l[n_segs],
            bump_l,
            StructuralBeamKind::CrushRail,
            &nodes,
            spec.crash_box_section,
            pm_cb,
            1.0,
            cfg.damping_ratio,
        ));
        beams.push(Self::make_beam(
            rail_r[n_segs],
            bump_r,
            StructuralBeamKind::CrushRail,
            &nodes,
            spec.crash_box_section,
            pm_cb,
            1.0,
            cfg.damping_ratio,
        ));
        // Front bumper crossbeam
        push_cabin(&mut beams, bump_l, bump_r, spec.rail_section);

        // Lower subframe crush rails
        let pm_sub = spec.subframe_section.aj_mean_crush_force_n()?;
        for &(a, b, trig) in &[
            (fw_sub_l, sub_mid_l, 1.02),
            (fw_sub_r, sub_mid_r, 1.02),
            (sub_mid_l, sub_tip_l, 1.00),
            (sub_mid_r, sub_tip_r, 1.00),
        ] {
            beams.push(Self::make_beam(
                a,
                b,
                StructuralBeamKind::CrushRail,
                &nodes,
                spec.subframe_section,
                pm_sub,
                trig,
                cfg.damping_ratio,
            ));
        }
        push_cabin(&mut beams, sub_mid_l, sub_mid_r, spec.subframe_section);
        push_cabin(&mut beams, sub_tip_l, sub_tip_r, spec.subframe_section);
        push_cabin(&mut beams, sub_tip_l, rail_l[n_segs], spec.apron_section);
        push_cabin(&mut beams, sub_tip_r, rail_r[n_segs], spec.apron_section);
        push_cabin(&mut beams, sub_tip_l, bump_l, spec.apron_section);
        push_cabin(&mut beams, sub_tip_r, bump_r, spec.apron_section);

        // Upper apron / shotgun rails
        let pm_apr = spec.apron_section.aj_mean_crush_force_n()?;
        for &(a, b, trig) in &[
            (fw_apr_l, apr_mid_l, 1.02),
            (fw_apr_r, apr_mid_r, 1.02),
            (apr_mid_l, apr_tip_l, 1.00),
            (apr_mid_r, apr_tip_r, 1.00),
        ] {
            beams.push(Self::make_beam(
                a,
                b,
                StructuralBeamKind::CrushRail,
                &nodes,
                spec.apron_section,
                pm_apr,
                trig,
                cfg.damping_ratio,
            ));
        }
        push_cabin(&mut beams, apr_tip_l, bump_l, spec.apron_section);
        push_cabin(&mut beams, apr_tip_r, bump_r, spec.apron_section);
        push_cabin(&mut beams, apr_tip_l, rail_l[n_segs], spec.apron_section);
        push_cabin(&mut beams, apr_tip_r, rail_r[n_segs], spec.apron_section);
        push_cabin(&mut beams, apr_mid_l, sub_mid_l, spec.apron_section);
        push_cabin(&mut beams, apr_mid_r, sub_mid_r, spec.apron_section);

        // Suspension & wheels (1.4 Hz natural frequency, 0.30 damping ratio, exact static equilibrium)
        let corner_mass = 0.25 * spec.curb_mass_kg;
        let omega_s = 2.0 * std::f64::consts::PI * 1.4;
        let k_susp = corner_mass * omega_s * omega_s;
        let c_susp = if cfg.damping_ratio > 0.0 {
            2.0 * 0.30 * (k_susp * corner_mass).sqrt()
        } else {
            0.0
        };
        let k_wishbone = 4.0e5;

        let make_wheel = |node_idx: usize, mounts: Vec<usize>, nodes: &[StructuralNode]| -> WheelUnit {
            let wp = nodes[node_idx].pos;
            let mount_c: Vec3 = mounts.iter().fold(Vec3::ZERO, |a, &m| a + nodes[m].pos)
                * (1.0 / (mounts.len() as f64));
            let static_sag = (corner_mass * cfg.gravity) / k_susp;
            let rest_len = (mount_c.y - wp.y) + static_sag;
            let offsets = mounts.iter().map(|&m| nodes[m].pos - wp).collect();
            WheelUnit {
                node: node_idx,
                mounts,
                radius: spec.wheel_radius_m,
                rest_len,
                k_susp,
                c_susp,
                k_wishbone,
                mount_local_offsets: offsets,
            }
        };

        let wheels = vec![
            make_wheel(w_fl, vec![sub_mid_l, fw_sub_l], &nodes),
            make_wheel(w_fr, vec![sub_mid_r, fw_sub_r], &nodes),
            make_wheel(w_rl, vec![sill_l[1]], &nodes),
            make_wheel(w_rr, vec![sill_r[1]], &nodes),
        ];

        // Optional powertrain mounts & unilateral firewall unit
        let firewall_nodes = vec![fw_rail_l, fw_rail_r, fw_sub_l, fw_sub_r];
        let powertrain = if let (Some(pt_idx), Some(pt)) = (pt_node_opt, spec.powertrain) {
            let mount_anchors = [fw_sub_l, fw_sub_r, sub_mid_l, sub_mid_r, fw_rail_l, fw_rail_r];
            let k_each = pt.mount_stiffness_n_m / (mount_anchors.len() as f64);
            let c_each = if cfg.damping_ratio > 0.0 {
                2.0 * 0.05 * (k_each * pt.mass_kg / 6.0).sqrt()
            } else {
                0.0
            };
            for &anc in &mount_anchors {
                let d = nodes[anc].pos - nodes[pt_idx].pos;
                let rest = d.length();
                let dir = d * (1.0 / rest);
                let ref_y = beam_ref_local_y(dir);
                let ref_z = dir.cross(ref_y).normalize();
                let q_e0 = quat_from_triad(dir, ref_y, ref_z);
                beams.push(StructuralBeam {
                    a: anc,
                    b: pt_idx,
                    kind: StructuralBeamKind::EngineMount,
                    rest_len: rest,
                    area: 1.0e-4,
                    iy: 1.0e-8,
                    iz: 1.0e-8,
                    j_torsion: 1.0e-8,
                    youngs_modulus: k_each * rest / 1.0e-4,
                    shear_modulus: 0.0,
                    yield_stress: pt.mount_yield_force_n / 1.0e-4,
                    pm_stat: pt.mount_yield_force_n,
                    p_peak_stat: pt.mount_yield_force_n,
                    mp_y: 0.0,
                    mp_z: 0.0,
                    kappa: 0.9,
                    cs_d: 1.0e9,
                    cs_p: 4.0,
                    fracture_strain: 0.50,
                    hardening_modulus: 0.0,
                    damping_c: c_each,
                    ref_local_y: ref_y,
                    q_e0,
                    eps_p_comp: 0.0,
                    eps_p_tens: 0.0,
                    max_eps_comp: 0.0,
                    bend_p_a: Vec3::ZERO,
                    bend_p_b: Vec3::ZERO,
                    fractured: false,
                    last_axial_force: 0.0,
                    last_bend_energy: 0.0,
                });
            }
            Some(PowertrainUnit {
                node: pt_idx,
                firewall_nodes: firewall_nodes.clone(),
                half_len: 0.5 * pt.length_m,
                firewall_stiffness: pt.firewall_stiffness_n_m,
                firewall_yield_force: pt.firewall_yield_force_n,
                firewall_pen_p: 0.0,
                front_crush_pen_p: 0.0,
            })
        } else {
            None
        };

        let n_nodes = nodes.len();
        let mut sim = Self {
            cfg,
            nodes,
            beams,
            wheels,
            powertrain,
            sensor_nodes: vec![sill_r[1], sill_l[1]],
            front_nodes: vec![bump_l, bump_r],
            rear_nodes: vec![sill_l[0], sill_r[0]],
            firewall_nodes,
            wall_x: x_bumper + 0.005,
            time_s: 0.0,
            initial_total_e_j: 0.0,
            initial_ke_j: 0.0,
            plastic_loss_j: 0.0,
            damping_loss_j: 0.0,
            max_abs_energy_residual_j: 0.0,
            max_firewall_contact_force_n: 0.0,
            ground_contacts_in_window: 0,
            forces: vec![Vec3::ZERO; n_nodes],
            torques: vec![Vec3::ZERO; n_nodes],
            vel_half: vec![Vec3::ZERO; n_nodes],
            omega_half: vec![Vec3::ZERO; n_nodes],
            roll_pos: vec![Vec3::ZERO; n_nodes],
            roll_vel: vec![Vec3::ZERO; n_nodes],
            roll_rot: vec![DQuat::IDENTITY; n_nodes],
            roll_omega: vec![Vec3::ZERO; n_nodes],
        };
        sim.record_initial_energy();
        Ok(sim)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_beam(
        a: usize,
        b: usize,
        kind: StructuralBeamKind,
        nodes: &[StructuralNode],
        sec: BoxRailSection,
        pm_stat: f64,
        trigger_scale: f64,
        damping_ratio: f64,
    ) -> StructuralBeam {
        let d = nodes[b].pos - nodes[a].pos;
        let rest_len = d.length().max(1.0e-6);
        let dir = d * (1.0 / rest_len);
        let area = sec.area_m2();
        let k_ax = sec.steel.youngs_modulus_pa * area / rest_len;
        let m_eff = (nodes[a].mass * nodes[b].mass) / (nodes[a].mass + nodes[b].mass).max(1.0e-6);
        let damping_c = if damping_ratio > 0.0 {
            2.0 * damping_ratio * (k_ax * m_eff).sqrt()
        } else {
            0.0
        };
        let squash = sec.squash_force_n();
        let p_peak_stat = (pm_stat * 1.40 * trigger_scale).min(squash);
        let ref_y = beam_ref_local_y(dir);
        let ref_z = dir.cross(ref_y).normalize();
        let q_e0 = quat_from_triad(dir, ref_y, ref_z);
        StructuralBeam {
            a,
            b,
            kind,
            rest_len,
            area,
            iy: sec.second_moment_y_m4(),
            iz: sec.second_moment_z_m4(),
            j_torsion: sec.torsional_j_m4(),
            youngs_modulus: sec.steel.youngs_modulus_pa,
            shear_modulus: sec.steel.shear_modulus_pa(),
            yield_stress: sec.steel.yield_stress_pa,
            pm_stat,
            p_peak_stat,
            mp_y: sec.plastic_moment_y_nm(),
            mp_z: sec.plastic_moment_z_nm(),
            kappa: sec.steel.densification_kappa,
            cs_d: sec.steel.cowper_symonds_d,
            cs_p: sec.steel.cowper_symonds_p,
            fracture_strain: sec.steel.fracture_strain,
            hardening_modulus: sec.steel.hardening_modulus_pa,
            damping_c,
            ref_local_y: ref_y,
            q_e0,
            eps_p_comp: 0.0,
            eps_p_tens: 0.0,
            max_eps_comp: 0.0,
            bend_p_a: Vec3::ZERO,
            bend_p_b: Vec3::ZERO,
            fractured: false,
            last_axial_force: 0.0,
            last_bend_energy: 0.0,
        }
    }

    pub fn total_mass_kg(&self) -> f64 {
        self.nodes.iter().map(|n| n.mass).sum()
    }

    pub fn cg_position(&self) -> Vec3 {
        let m_tot = self.total_mass_kg();
        let sum = self
            .nodes
            .iter()
            .fold(Vec3::ZERO, |acc, n| acc + n.pos * n.mass);
        sum * (1.0 / m_tot.max(1.0e-9))
    }

    pub fn kinetic_energy_j(&self) -> f64 {
        self.nodes
            .iter()
            .map(|n| 0.5 * n.mass * n.vel.length_sq() + 0.5 * n.inertia * n.omega.length_sq())
            .sum()
    }

    /// Current conservative internal + contact + gravitational potential energy (J).
    pub fn potential_energy_j(&self) -> f64 {
        let mut pe = 0.0_f64;
        // Gravitational potential
        for n in &self.nodes {
            pe += n.mass * self.cfg.gravity * n.pos.y;
        }
        // Beam axial elastic + bending elastic potential
        for b in &self.beams {
            if b.fractured {
                continue;
            }
            let len = (self.nodes[b.b].pos - self.nodes[b.a].pos).length();
            let eps_c = (b.rest_len - len) / b.rest_len;
            let eps_el = eps_c - b.eps_p_comp + b.eps_p_tens;
            let k_ax = b.youngs_modulus * b.area / b.rest_len;
            let d_el = eps_el * b.rest_len;
            pe += 0.5 * k_ax * d_el * d_el;
            pe += b.last_bend_energy;
        }
        // Barrier elastic contact
        for (idx, n) in self.nodes.iter().enumerate() {
            if n.wall_contactable {
                let extra_r = self.node_wall_half_extent(idx);
                let pen = (n.pos.x + extra_r) - self.wall_x;
                if pen > 0.0 {
                    pe += 0.5 * self.cfg.wall_stiffness_n_m * pen * pen;
                }
            }
        }
        // Occupant-cell minimum crushed stack clearance contact (prevents front-to-firewall inversion)
        if !self.front_nodes.is_empty() && !self.firewall_nodes.is_empty() && self.wheels.len() >= 2 {
            let fw_x = self.firewall_nodes.iter().map(|&i| self.nodes[i].pos.x).sum::<f64>()
                / (self.firewall_nodes.len() as f64);
            let front_x = self.front_nodes.iter().map(|&i| self.nodes[i].pos.x).sum::<f64>()
                / (self.front_nodes.len() as f64);
            let min_stack = 0.14_f64;
            let pen_cell = min_stack - (front_x - fw_x);
            if pen_cell > 0.0 {
                pe += 0.5 * 2.0e7 * pen_cell * pen_cell;
            }
        }
        // Suspension & wheel contact potential
        for w in &self.wheels {
            let wp = self.nodes[w.node].pos;
            let pen_g = w.radius - wp.y;
            if pen_g > 0.0 {
                pe += 0.5 * 1.8e5 * pen_g * pen_g;
            }
            let mut mount_c = Vec3::ZERO;
            for &m in &w.mounts {
                mount_c += self.nodes[m].pos;
            }
            mount_c *= 1.0 / (w.mounts.len() as f64);
            let dy = (mount_c.y - wp.y) - w.rest_len;
            pe += 0.5 * w.k_susp * dy * dy;
            // Jounce bump stop engages when suspension compresses > 0.11 m past static equilibrium
            let jounce_pen = -dy - 0.11;
            if jounce_pen > 0.0 {
                pe += 0.5 * (20.0 * w.k_susp) * jounce_pen * jounce_pen;
            }
            for (mi, &m) in w.mounts.iter().enumerate() {
                let err = self.nodes[m].pos - wp - w.mount_local_offsets[mi];
                pe += 0.5 * w.k_wishbone * (err.x * err.x + err.z * err.z);
            }
        }
        // Powertrain firewall & front-stack contact potential
        if let Some(pt) = &self.powertrain {
            let fw_x = pt
                .firewall_nodes
                .iter()
                .map(|&i| self.nodes[i].pos.x)
                .sum::<f64>()
                / (pt.firewall_nodes.len() as f64);
            let eng_rear_x = self.nodes[pt.node].pos.x - pt.half_len;
            let pen_el = (fw_x - eng_rear_x) - pt.firewall_pen_p;
            if pen_el > 0.0 {
                pe += 0.5 * pt.firewall_stiffness * pen_el * pen_el;
            }
            let eng_front_x = self.nodes[pt.node].pos.x + pt.half_len;
            let pen_front_el = (eng_front_x - self.wall_x) - pt.front_crush_pen_p;
            if pen_front_el > 0.0 {
                pe += 0.5 * self.cfg.wall_stiffness_n_m * pen_front_el * pen_front_el;
            }
        }
        pe
    }

    fn record_initial_energy(&mut self) {
        self.compute_forces_and_torques(false);
        self.initial_ke_j = self.kinetic_energy_j();
        self.initial_total_e_j = self.initial_ke_j + self.potential_energy_j();
    }

    pub fn sensor_vel_x(&self) -> f64 {
        let mut p = 0.0;
        let mut m = 0.0;
        for &i in &self.sensor_nodes {
            p += self.nodes[i].mass * self.nodes[i].vel.x;
            m += self.nodes[i].mass;
        }
        p / m.max(1.0e-9)
    }

    pub fn front_mean_x(&self) -> f64 {
        self.front_nodes
            .iter()
            .map(|&i| self.nodes[i].pos.x)
            .sum::<f64>()
            / (self.front_nodes.len() as f64)
    }

    pub fn rear_mean_x(&self) -> f64 {
        self.rear_nodes
            .iter()
            .map(|&i| self.nodes[i].pos.x)
            .sum::<f64>()
            / (self.rear_nodes.len() as f64)
    }

    #[inline]
    fn node_wall_half_extent(&self, idx: usize) -> f64 {
        if let Some(w) = self.wheels.iter().find(|w| w.node == idx) {
            return w.radius;
        }
        if let Some(pt) = &self.powertrain {
            if pt.node == idx {
                return pt.half_len;
            }
        }
        0.0
    }

    pub fn any_wall_contact(&self) -> bool {
        for (idx, n) in self.nodes.iter().enumerate() {
            if n.wall_contactable {
                let extra_r = self.node_wall_half_extent(idx);
                if n.pos.x + extra_r >= self.wall_x {
                    return true;
                }
            }
        }
        false
    }

    pub fn any_chassis_ground_contact(&self) -> bool {
        self.nodes
            .iter()
            .enumerate()
            .any(|(i, n)| !self.wheels.iter().any(|w| w.node == i) && n.pos.y <= 0.0)
    }

    /// Evaluates internal, contact, wheel, and firewall forces & torques.
    /// When `update_plasticity` is true, advances plastic state and accumulates exact dissipation.
    fn compute_forces_and_torques(&mut self, update_plasticity: bool) {
        self.forces.fill(Vec3::ZERO);
        self.torques.fill(Vec3::ZERO);
        let h = self.cfg.dt_s;

        // Gravity
        for (i, n) in self.nodes.iter().enumerate() {
            self.forces[i].y -= n.mass * self.cfg.gravity;
        }

        // Rigid barrier contact (x = self.wall_x, normal -X)
        let k_wall = self.cfg.wall_stiffness_n_m;
        for (idx, n) in self.nodes.iter().enumerate() {
            if n.wall_contactable {
                let extra_r = self.node_wall_half_extent(idx);
                let pen = (n.pos.x + extra_r) - self.wall_x;
                if pen > 0.0 {
                    self.forces[idx].x -= k_wall * pen;
                }
            }
        }

        // Unilateral occupant-cell contact (prevents crushed front crossbeam from passing firewall)
        if !self.front_nodes.is_empty() && !self.firewall_nodes.is_empty() && self.wheels.len() >= 2 {
            let inv_fw = 1.0 / (self.firewall_nodes.len() as f64);
            let inv_fr = 1.0 / (self.front_nodes.len() as f64);
            let fw_x = self.firewall_nodes.iter().map(|&i| self.nodes[i].pos.x).sum::<f64>() * inv_fw;
            let front_x = self.front_nodes.iter().map(|&i| self.nodes[i].pos.x).sum::<f64>() * inv_fr;
            let min_stack = 0.14_f64;
            let pen_cell = min_stack - (front_x - fw_x);
            if pen_cell > 0.0 {
                let f_cell = 2.0e7 * pen_cell;
                for &i in &self.front_nodes {
                    self.forces[i].x += f_cell * inv_fr;
                }
                for &i in &self.firewall_nodes {
                    self.forces[i].x -= f_cell * inv_fw;
                }
            }
        }

        // Suspension & tyre-ground forces
        for w in &self.wheels {
            let wp = self.nodes[w.node].pos;
            let wv = self.nodes[w.node].vel;
            let pen_g = w.radius - wp.y;
            if pen_g > 0.0 {
                self.forces[w.node].y += 1.8e5 * pen_g;
            }
            let inv_m = 1.0 / (w.mounts.len() as f64);
            let mut mount_c = Vec3::ZERO;
            let mut mount_v = Vec3::ZERO;
            for &m in &w.mounts {
                mount_c += self.nodes[m].pos;
                mount_v += self.nodes[m].vel;
            }
            mount_c *= inv_m;
            mount_v *= inv_m;

            let dy = (mount_c.y - wp.y) - w.rest_len;
            let dvy = mount_v.y - wv.y;
            let mut f_susp_y = -w.k_susp * dy - w.c_susp * dvy;
            let jounce_pen = -dy - 0.11;
            if jounce_pen > 0.0 {
                f_susp_y += (20.0 * w.k_susp) * jounce_pen;
            }
            self.forces[w.node].y -= f_susp_y;
            for &m in &w.mounts {
                self.forces[m].y += f_susp_y * inv_m;
            }
            if update_plasticity {
                self.damping_loss_j += (w.c_susp * dvy * dvy) * h;
            }

            // Wishbone horizontal alignment (x and z)
            for (mi, &m) in w.mounts.iter().enumerate() {
                let err = self.nodes[m].pos - wp - w.mount_local_offsets[mi];
                let fx = w.k_wishbone * err.x;
                let fz = w.k_wishbone * err.z;
                self.forces[m].x -= fx;
                self.forces[m].z -= fz;
                self.forces[w.node].x += fx;
                self.forces[w.node].z += fz;
            }
        }

        // Unilateral powertrain-to-firewall & powertrain-to-front-stack plastic contact
        let plasticity_on = self.cfg.plasticity_enabled;
        let k_wall_pt = self.cfg.wall_stiffness_n_m;
        if let Some(pt) = &mut self.powertrain {
            let inv_fw = 1.0 / (pt.firewall_nodes.len() as f64);
            let mut fw_x = 0.0;
            for &i in &pt.firewall_nodes {
                fw_x += self.nodes[i].pos.x;
            }
            fw_x *= inv_fw;
            let eng_rear_x = self.nodes[pt.node].pos.x - pt.half_len;
            let pen = fw_x - eng_rear_x;
            let pen_el = pen - pt.firewall_pen_p;
            if pen_el > 0.0 {
                let mut f_fw = pt.firewall_stiffness * pen_el;
                if plasticity_on {
                    let h_fw = 6.0e5_f64;
                    let f_lim = pt.firewall_yield_force + h_fw * pt.firewall_pen_p;
                    if f_fw > f_lim {
                        let d_pen_p = (f_fw - f_lim) / (pt.firewall_stiffness + h_fw);
                        if update_plasticity {
                            pt.firewall_pen_p += d_pen_p;
                            self.plastic_loss_j += f_lim * d_pen_p;
                        }
                        f_fw = f_lim;
                    }
                }
                if f_fw > self.max_firewall_contact_force_n {
                    self.max_firewall_contact_force_n = f_fw;
                }
                self.forces[pt.node].x += f_fw;
                for &i in &pt.firewall_nodes {
                    self.forces[i].x -= f_fw * inv_fw;
                }
            }

            // Engine front-face against crushed radiator/core stack & barrier
            let eng_front_x = self.nodes[pt.node].pos.x + pt.half_len;
            let pen_front = eng_front_x - self.wall_x;
            let pen_front_el = pen_front - pt.front_crush_pen_p;
            if pen_front_el > 0.0 {
                let mut f_front = k_wall_pt * pen_front_el;
                if plasticity_on && pt.front_crush_pen_p < 0.050 {
                    // Plastic radiator/accessory crush for up to 5 cm before solid engine-block lockup
                    let f_yield = 65_000.0;
                    if f_front > f_yield {
                        let d_p = ((f_front - f_yield) / k_wall_pt)
                            .min(0.050 - pt.front_crush_pen_p);
                        if update_plasticity {
                            pt.front_crush_pen_p += d_p;
                            self.plastic_loss_j += f_yield * d_p;
                        }
                        f_front = f_yield;
                    }
                }
                self.forces[pt.node].x -= f_front;
            }
        }

        // 6-DOF Co-rotational Beams (Axial Abramowicz-Jones + Cowper-Symonds + Bending Hinges)
        let rate_on = self.cfg.rate_sensitivity_enabled;
        let fracture_on = self.cfg.fracture_enabled;

        for b in &mut self.beams {
            if b.fractured {
                b.last_axial_force = 0.0;
                b.last_bend_energy = 0.0;
                continue;
            }
            let pa = self.nodes[b.a].pos;
            let pb = self.nodes[b.b].pos;
            let va = self.nodes[b.a].vel;
            let vb = self.nodes[b.b].vel;
            let qa = self.nodes[b.a].rot;
            let qb = self.nodes[b.b].rot;

            let d = pb - pa;
            let len = d.length().max(1.0e-9);
            let e1 = d * (1.0 / len);

            // Ductile tensile fracture check
            let eps_c = (b.rest_len - len) / b.rest_len;
            if fracture_on && -eps_c > b.fracture_strain {
                b.fractured = true;
                b.last_axial_force = 0.0;
                b.last_bend_energy = 0.0;
                continue;
            }

            let v_rel_ax = (vb - va).dot(e1);
            let eps_dot_comp = -v_rel_ax / b.rest_len;
            let k_ax = b.youngs_modulus * b.area / b.rest_len;
            let ea = b.youngs_modulus * b.area;

            // Axial constitutive response (positive f_comp = pushing nodes apart)
            let mut f_comp = ea * (eps_c - b.eps_p_comp + b.eps_p_tens);

            if plasticity_on {
                if b.kind == StructuralBeamKind::CrushRail {
                    // Track peak compressive strain for progressive folding envelope
                    if eps_c > b.max_eps_comp {
                        b.max_eps_comp = eps_c;
                    }
                    // Smooth buckling trigger softening -> Abramowicz-Jones plateau -> densification
                    let trigger_decay = libm::exp(-b.eps_p_comp / 0.045);
                    let plateau_hard = 0.08 * (b.eps_p_comp / b.kappa.max(0.1)).min(1.0);
                    let mut f_stat = b.pm_stat
                        + (b.p_peak_stat - b.pm_stat) * trigger_decay
                        + b.pm_stat * plateau_hard;

                    // Densification rise once compressive strain exceeds kappa = 0.73
                    if eps_c > b.kappa {
                        let over = ((eps_c - b.kappa) / (1.0 - b.kappa).max(0.05)).min(1.5);
                        f_stat += 0.35 * ea * over * over;
                    }

                    // Cowper-Symonds strain-rate enhancement on active plastic loading
                    let rate_factor = if rate_on && eps_dot_comp > 0.0 {
                        let ratio = (eps_dot_comp / b.cs_d).max(0.0);
                        1.0 + libm::pow(ratio, 1.0 / b.cs_p)
                    } else {
                        1.0
                    };
                    let f_env = f_stat * rate_factor;

                    // Compression yield / progressive folding return
                    if f_comp > f_env {
                        let eps_p_new = (eps_c + b.eps_p_tens - f_env / ea).max(b.eps_p_comp);
                        if update_plasticity {
                            let d_delta_p = (eps_p_new - b.eps_p_comp) * b.rest_len;
                            self.plastic_loss_j += f_env * d_delta_p;
                        }
                        b.eps_p_comp = eps_p_new;
                        f_comp = f_env;
                    }
                    // Tensile elastic-plastic cap
                    let f_tens_lim = b.yield_stress * b.area;
                    if -f_comp > f_tens_lim {
                        let eps_t_new = ((-eps_c) + b.eps_p_comp - f_tens_lim / ea).max(b.eps_p_tens);
                        if update_plasticity {
                            let d_delta_t = (eps_t_new - b.eps_p_tens) * b.rest_len;
                            self.plastic_loss_j += f_tens_lim * d_delta_t;
                        }
                        b.eps_p_tens = eps_t_new;
                        f_comp = -f_tens_lim;
                    }
                } else {
                    // Bilinear kinematic/isotropic elastic-plastic frame or engine mount
                    let yield_f = if b.kind == StructuralBeamKind::EngineMount {
                        b.pm_stat
                    } else {
                        b.yield_stress * b.area
                    };
                    let f_lim_comp = yield_f + b.hardening_modulus * b.area * b.eps_p_comp;
                    if f_comp > f_lim_comp {
                        let eps_p_new = (eps_c + b.eps_p_tens - f_lim_comp / ea).max(b.eps_p_comp);
                        if update_plasticity {
                            let d_delta_p = (eps_p_new - b.eps_p_comp) * b.rest_len;
                            self.plastic_loss_j += f_lim_comp * d_delta_p;
                        }
                        b.eps_p_comp = eps_p_new;
                        f_comp = f_lim_comp;
                    }
                    let f_lim_tens = yield_f + b.hardening_modulus * b.area * b.eps_p_tens;
                    if -f_comp > f_lim_tens {
                        let eps_t_new = ((-eps_c) + b.eps_p_comp - f_lim_tens / ea).max(b.eps_p_tens);
                        if update_plasticity {
                            let d_delta_t = (eps_t_new - b.eps_p_tens) * b.rest_len;
                            self.plastic_loss_j += f_lim_tens * d_delta_t;
                        }
                        b.eps_p_tens = eps_t_new;
                        f_comp = -f_lim_tens;
                    }
                }
            } else {
                // Pure elastic potential mode (keep exact k_ax * (rest_len - len))
                f_comp = k_ax * (b.rest_len - len);
            }

            // Axial viscous damping
            let f_damp = -b.damping_c * v_rel_ax;
            if update_plasticity && b.damping_c > 0.0 {
                self.damping_loss_j += b.damping_c * v_rel_ax * v_rel_ax * h;
            }
            b.last_axial_force = f_comp;

            // Total axial force on node b (along +e1) and node a (along -e1)
            let mut f_on_b = e1 * (f_comp + f_damp);

            // Co-rotational 6-DOF bending & torsion (skip on 1D engine mounts)
            if b.kind != StructuralBeamKind::EngineMount {
                let q_mid = qa.slerp(qb, 0.5);
                let y_try = q_mid.rotate_vec(b.ref_local_y);
                let y_orth = y_try - e1 * y_try.dot(e1);
                let e2 = y_orth.try_normalize(1.0e-12).unwrap_or_else(|| beam_ref_local_y(e1));
                let e3 = e1.cross(e2).normalize();
                let q_e = quat_from_triad(e1, e2, e3);
                let q_e_conj = q_e.conjugate();

                let dq_a = q_e_conj * (qa * b.q_e0);
                let dq_b = q_e_conj * (qb * b.q_e0);
                let (ax_a, ang_a) = dq_a.to_axis_angle(1.0e-18);
                let (ax_b, ang_b) = dq_b.to_axis_angle(1.0e-18);
                let th_a = ax_a * ang_a;
                let th_b = ax_b * ang_b;

                let ky = b.youngs_modulus * b.iy / b.rest_len;
                let kz = b.youngs_modulus * b.iz / b.rest_len;
                let kt = b.shear_modulus * b.j_torsion / b.rest_len;

                let mut mx_b = kt * (th_b.x - th_a.x);
                let ea_y = th_a.y - b.bend_p_a.y;
                let eb_y = th_b.y - b.bend_p_b.y;
                let mut my_a = ky * (4.0 * ea_y + 2.0 * eb_y);
                let mut my_b = ky * (2.0 * ea_y + 4.0 * eb_y);

                let ea_z = th_a.z - b.bend_p_a.z;
                let eb_z = th_b.z - b.bend_p_b.z;
                let mut mz_a = kz * (4.0 * ea_z + 2.0 * eb_z);
                let mut mz_b = kz * (2.0 * ea_z + 4.0 * eb_z);

                if plasticity_on {
                    let mut clamp_hinge = |m_val: &mut f64, theta_val: f64, theta_p: &mut f64, k_b: f64, mp: f64| {
                        if mp > 0.0 && m_val.abs() > mp {
                            let m_clamped = m_val.signum() * mp;
                            let d_theta_p = (*m_val - m_clamped) / (4.0 * k_b.max(1.0));
                            if update_plasticity {
                                self.plastic_loss_j += mp * d_theta_p.abs();
                                *theta_p += d_theta_p;
                            }
                            let _ = theta_val;
                            *m_val = m_clamped;
                        }
                    };
                    clamp_hinge(&mut my_a, th_a.y, &mut b.bend_p_a.y, ky, b.mp_y);
                    clamp_hinge(&mut my_b, th_b.y, &mut b.bend_p_b.y, ky, b.mp_y);
                    clamp_hinge(&mut mz_a, th_a.z, &mut b.bend_p_a.z, kz, b.mp_z);
                    clamp_hinge(&mut mz_b, th_b.z, &mut b.bend_p_b.z, kz, b.mp_z);
                    let mp_t = 0.5 * (b.mp_y + b.mp_z);
                    if mp_t > 0.0 && mx_b.abs() > mp_t {
                        mx_b = mx_b.signum() * mp_t;
                    }
                }

                // Exact conservative bending + torsion potential energy for elastic accounting
                let ea_y_c = th_a.y - b.bend_p_a.y;
                let eb_y_c = th_b.y - b.bend_p_b.y;
                let ea_z_c = th_a.z - b.bend_p_a.z;
                let eb_z_c = th_b.z - b.bend_p_b.z;
                let dtx = th_b.x - th_a.x;
                b.last_bend_energy = 2.0 * ky * (ea_y_c * ea_y_c + ea_y_c * eb_y_c + eb_y_c * eb_y_c)
                    + 2.0 * kz * (ea_z_c * ea_z_c + ea_z_c * eb_z_c + eb_z_c * eb_z_c)
                    + 0.5 * kt * dtx * dtx;

                // Transverse shear equilibrium: d x f_b + tau_a + tau_b = 0 identically
                let v_e2 = (mz_a + mz_b) / len;
                let v_e3 = -(my_a + my_b) / len;
                f_on_b += e2 * v_e2 + e3 * v_e3;

                let tau_a_local = Vec3::new(mx_b, -my_a, -mz_a);
                let tau_b_local = Vec3::new(-mx_b, -my_b, -mz_b);
                self.torques[b.a] += q_e.rotate_vec(tau_a_local);
                self.torques[b.b] += q_e.rotate_vec(tau_b_local);
            } else {
                b.last_bend_energy = 0.0;
            }

            self.forces[b.b] += f_on_b;
            self.forces[b.a] -= f_on_b;
        }
    }

    /// Advances the simulation by one explicit velocity-Verlet substep of `self.cfg.dt_s`.
    pub fn step(&mut self) -> Result<(), String> {
        let h = self.cfg.dt_s;
        if !h.is_finite() || h <= 0.0 {
            return Err(format!("invalid structural step dt_s = {h}"));
        }
        let half_h = 0.5 * h;
        let n = self.nodes.len();
        if self.roll_pos.len() != n {
            self.roll_pos.resize(n, Vec3::ZERO);
            self.roll_vel.resize(n, Vec3::ZERO);
            self.roll_rot.resize(n, DQuat::IDENTITY);
            self.roll_omega.resize(n, Vec3::ZERO);
        }
        for i in 0..n {
            let nd = &self.nodes[i];
            if !nd.mass.is_finite() || nd.mass <= 0.0 || !nd.inertia.is_finite() || nd.inertia <= 0.0
            {
                return Err(format!(
                    "non-finite or non-positive mass/inertia at node {i} at t={:.5} s",
                    self.time_s
                ));
            }
            if !nd.pos.is_finite()
                || !nd.vel.is_finite()
                || !nd.omega.is_finite()
                || !dquat_finite(nd.rot)
                || !self.forces[i].is_finite()
                || !self.torques[i].is_finite()
            {
                return Err(format!("non-finite input state at node {i} at t={:.5} s", self.time_s));
            }
            self.roll_pos[i] = nd.pos;
            self.roll_vel[i] = nd.vel;
            self.roll_rot[i] = nd.rot;
            self.roll_omega[i] = nd.omega;
        }
        let prev_plastic_loss = self.plastic_loss_j;
        let prev_damping_loss = self.damping_loss_j;

        // If time == 0, forces are already initialized from record_initial_energy; otherwise reuse
        // end-of-step forces from previous step (Velocity-Verlet FSAL).
        for i in 0..n {
            let inv_m = 1.0 / self.nodes[i].mass;
            let inv_i = 1.0 / self.nodes[i].inertia;
            let vh = self.nodes[i].vel + self.forces[i] * (half_h * inv_m);
            let wh = self.nodes[i].omega + self.torques[i] * (half_h * inv_i);
            self.vel_half[i] = vh;
            self.omega_half[i] = wh;
            self.nodes[i].pos += vh * h;

            let w_norm = wh.length();
            if w_norm > 1.0e-14 {
                let dq = DQuat::from_axis_angle(wh * (1.0 / w_norm), w_norm * h);
                self.nodes[i].rot = (dq * self.nodes[i].rot).normalize_or_identity(1.0e-18);
            }
            // Supply half-step velocity for rate/damping force evaluation at t + h
            self.nodes[i].vel = vh;
            self.nodes[i].omega = wh;
        }

        self.compute_forces_and_torques(true);

        for i in 0..n {
            let inv_m = 1.0 / self.nodes[i].mass;
            let inv_i = 1.0 / self.nodes[i].inertia;
            let v_new = self.vel_half[i] + self.forces[i] * (half_h * inv_m);
            let w_new = self.omega_half[i] + self.torques[i] * (half_h * inv_i);
            if !v_new.is_finite()
                || !w_new.is_finite()
                || !self.nodes[i].pos.is_finite()
                || !dquat_finite(self.nodes[i].rot)
                || self.nodes[i].pos.length_sq() > 1.0e8
            {
                for j in 0..n {
                    self.nodes[j].pos = self.roll_pos[j];
                    self.nodes[j].vel = self.roll_vel[j];
                    self.nodes[j].rot = self.roll_rot[j];
                    self.nodes[j].omega = self.roll_omega[j];
                }
                self.plastic_loss_j = prev_plastic_loss;
                self.damping_loss_j = prev_damping_loss;
                self.compute_forces_and_torques(false);
                return Err(format!("non-finite state at node {i} at t={:.5} s", self.time_s));
            }
            self.nodes[i].vel = v_new;
            self.nodes[i].omega = w_new;
        }
        self.time_s += h;

        let e_now = self.kinetic_energy_j() + self.potential_energy_j();
        let accounted = e_now + self.plastic_loss_j + self.damping_loss_j;
        let res = (accounted - self.initial_total_e_j).abs();
        if res > self.max_abs_energy_residual_j {
            self.max_abs_energy_residual_j = res;
        }
        Ok(())
    }
}

/// Evaluates Negative Control (b): single box-rail axial impact against Abramowicz-Jones theory.
pub fn run_single_rail_validation(
    section: BoxRailSection,
    length_m: f64,
    n_segs: usize,
    backing_mass_kg: f64,
    speed_mps: f64,
    cfg: StructuralSolverConfig,
) -> Result<SingleRailEval, String> {
    let theo_pm = section.aj_mean_crush_force_n()?;
    let theo_h = section.aj_half_fold_length_m()?;
    let mut sim = StructuralSim::single_rail(section, length_m, n_segs, backing_mass_kg, speed_mps, cfg)?;
    let n_steps = (cfg.duration_s / cfg.dt_s).round() as usize;

    let mut pre_samples = Vec::new();
    let mut post_samples = Vec::new();
    let mut plateau_samples = Vec::new();
    let mut max_strain = 0.0_f64;

    for _ in 0..n_steps {
        sim.step()?;
        let cur_len = (sim.nodes[n_segs].pos.x - sim.nodes[0].pos.x).max(0.0);
        let strain = (length_m - cur_len) / length_m;
        max_strain = max_strain.max(strain);

        let wall_f = {
            let pen = sim.nodes[n_segs].pos.x - sim.wall_x;
            if pen > 0.0 {
                cfg.wall_stiffness_n_m * pen
            } else {
                0.0
            }
        };
        if wall_f > 0.0 && sim.nodes[0].vel.x > 0.5 {
            if strain > 0.15 && strain < 0.65 {
                plateau_samples.push(wall_f);
            }
            if strain > 0.50 && strain < 0.68 {
                pre_samples.push(wall_f);
            } else if strain > 0.74 {
                post_samples.push(wall_f);
            }
        }
    }

    let mean = |xs: &[f64]| -> f64 {
        if xs.is_empty() {
            0.0
        } else {
            xs.iter().sum::<f64>() / (xs.len() as f64)
        }
    };
    let sim_plateau = mean(&plateau_samples);
    let pre_f = mean(&pre_samples);
    let post_f = mean(&post_samples);

    Ok(SingleRailEval {
        section_desc: format!(
            "{}x{}x{} mm {}",
            section.width_mm, section.height_mm, section.wall_t_mm, section.steel.name
        ),
        theoretical_aj_mean_force_n: theo_pm,
        theoretical_half_fold_m: theo_h,
        simulated_plateau_mean_force_n: sim_plateau,
        plateau_rel_err: (sim_plateau - theo_pm).abs() / theo_pm.max(1.0),
        pre_densification_force_n: pre_f,
        post_densification_force_n: post_f,
        densification_rise_ratio: if pre_f > 1.0 { post_f / pre_f } else { 0.0 },
        max_crush_strain: max_strain,
        max_rel_energy_residual: sim.max_abs_energy_residual_j / sim.initial_ke_j.max(1.0),
    })
}

/// Runs a full vehicle frontal impact evaluation (with optional NHTSA reference pulse scoring).
pub fn run_vehicle_crash(
    spec: &VehicleGeometrySpec,
    speed_kmh: f64,
    cfg: StructuralSolverConfig,
    reference_paths: Option<(&Path, &Path)>,
) -> Result<StructuralEval, String> {
    let speed_mps = speed_kmh / 3.6;
    let mut sim = StructuralSim::from_vehicle_spec(spec, speed_mps, cfg)?;
    let total_mass = sim.total_mass_kg();
    let cg0 = sim.cg_position();
    let x_fa = 0.5 * spec.wheelbase_m;
    let cg_behind_fa = x_fa - cg0.x;
    let l0 = (sim.front_mean_x() - sim.rear_mean_x()).abs();

    let h = cfg.dt_s;
    let n_steps = (cfg.duration_s / h).round() as usize;
    let mut u = Vec::with_capacity(n_steps + 1);
    let mut len_hist = Vec::with_capacity(n_steps + 1);
    let mut ground_hist = Vec::with_capacity(n_steps + 1);
    let mut contact: Option<usize> = None;

    u.push(sim.sensor_vel_x());
    len_hist.push(l0);
    ground_hist.push(sim.any_chassis_ground_contact());

    for k in 1..=n_steps {
        sim.step()?;
        u.push(sim.sensor_vel_x());
        len_hist.push((sim.front_mean_x() - sim.rear_mean_x()).abs());
        ground_hist.push(sim.any_chassis_ground_contact());
        if contact.is_none() && sim.any_wall_contact() {
            contact = Some(k);
        }
    }

    let kc = contact.ok_or_else(|| format!("{}: no barrier contact", spec.name))?;
    let v0 = u[kc - 1];
    let win_s = 0.15_f64;
    let n_win = (win_s / h * (1.0 + 1e-9)).floor() as usize + 1;
    let end_idx = (kc + n_win - 1).min(len_hist.len() - 1);
    let ground_contacts_in_window = ground_hist[kc..=end_idx].iter().filter(|&&g| g).count();
    sim.ground_contacts_in_window = ground_contacts_in_window;

    let min_len = len_hist[kc..=end_idx]
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min);
    let max_dynamic_crush_m = l0 - min_len;

    let tail_steps = (0.02 / h * (1.0 + 1e-9)).floor() as usize;
    let tail_start = end_idx.saturating_sub(tail_steps);
    let mean_len_tail = len_hist[tail_start..=end_idx].iter().sum::<f64>()
        / ((end_idx - tail_start + 1) as f64);
    let static_crush_m = l0 - mean_len_tail;

    let accel: Vec<f64> = u.windows(2).map(|w| (w[1] - w[0]) / h).collect();
    let s60_all = cfc_filter(&accel, h, 60.0).map_err(|e| e.to_string())?;
    let s180_all = cfc_filter(&accel, h, 180.0).map_err(|e| e.to_string())?;

    // Resample onto standard 10 kHz (`h_out = 0.0001 s`) grid for ISO 18571 / CORA parity
    let h_out = 0.0001_f64;
    let stride = (h_out / h).round().max(1.0) as usize;
    let n_win_out = ((win_s / h_out * (1.0 + 1e-9)).floor() as usize + 1)
        .min((s60_all.len().saturating_sub(kc - 1)) / stride);
    let s60: Vec<f64> = (0..n_win_out)
        .map(|j| s60_all[kc - 1 + j * stride])
        .collect();
    let s180: Vec<f64> = (0..n_win_out)
        .map(|j| s180_all[kc - 1 + j * stride])
        .collect();

    let (sim_peak, sim_peak_time_s) = peak(&s60, h_out).map_err(|e| e.to_string())?;
    let sim_dv = delta_v(&s180, h_out).map_err(|e| e.to_string())?;
    let sim_dur = duration(&s60, h_out, 20.0).map_err(|e| e.to_string())?.unwrap_or(0.0);
    let sim_olc = olc(&s180, h_out, v0).map_err(|e| e.to_string())?.unwrap_or(0.0);

    let (cora, ref_dv, ref_peak, ref_static_crush, ref_dur, ref_olc) =
        if let Some((pulse_path, meta_path)) = reference_paths {
            let refp = load_pulse(pulse_path).map_err(|e| e.to_string())?;
            let meta = load_meta(meta_path).map_err(|e| e.to_string())?;
            let r60_full = Pulse {
                t0: refp.t0,
                dt: refp.dt,
                accel: cfc_filter(&refp.accel, refp.dt, 60.0).map_err(|e| e.to_string())?,
            };
            let r180_full = Pulse {
                t0: refp.t0,
                dt: refp.dt,
                accel: cfc_filter(&refp.accel, refp.dt, 180.0).map_err(|e| e.to_string())?,
            };
            let r60 = resample_at(&r60_full, 0.0, h_out, n_win_out).map_err(|e| e.to_string())?;
            let r180 = resample_at(&r180_full, 0.0, h_out, n_win_out).map_err(|e| e.to_string())?;
            let c_score = score_iso18571(&s60, &r60.accel, h_out, &CoraConfig::default())?;
            let (rp, _) = peak(&r60.accel, h_out).map_err(|e| e.to_string())?;
            let rdv = delta_v(&r180.accel, h_out).map_err(|e| e.to_string())?;
            let rdur = duration(&r60.accel, h_out, 20.0).map_err(|e| e.to_string())?.unwrap_or(0.0);
            let rolc = olc(&r180.accel, h_out, meta.speed_kmh / 3.6)
                .map_err(|e| e.to_string())?
                .unwrap_or(0.0);
            (
                Some(c_score),
                Some(rdv),
                Some(rp),
                meta.static_crush_m,
                Some(rdur),
                Some(rolc),
            )
        } else {
            (None, None, None, None, None, None)
        };

    let final_ke_j = sim.kinetic_energy_j();
    let fractured_beams = sim.beams.iter().filter(|b| b.fractured).count();

    Ok(StructuralEval {
        label: spec.name.clone(),
        total_mass_kg: total_mass,
        cg_height_m: cg0.y,
        cg_behind_front_axle_m: cg_behind_fa,
        derived_firewall_clearance_m: spec.firewall_clearance_m(),
        initial_ke_j: sim.initial_ke_j,
        final_ke_j,
        rebound_speed_mps: -sim.sensor_vel_x(),
        static_crush_m,
        max_dynamic_crush_m,
        sim_dv_mps: sim_dv,
        sim_peak_accel_mps2: sim_peak,
        sim_peak_time_s,
        sim_dur_s: sim_dur,
        sim_olc_mps2: sim_olc,
        plastic_loss_j: sim.plastic_loss_j,
        damping_loss_j: sim.damping_loss_j,
        numerical_energy_defect_j: sim.max_abs_energy_residual_j,
        max_rel_energy_residual: sim.max_abs_energy_residual_j / sim.initial_ke_j.max(1.0),
        max_firewall_contact_force_n: sim.max_firewall_contact_force_n,
        ground_contacts_in_window,
        fractured_beams,
        cora,
        ref_dv_mps: ref_dv,
        ref_peak_accel_mps2: ref_peak,
        ref_static_crush_m: ref_static_crush,
        ref_dur_s: ref_dur,
        ref_olc_mps2: ref_olc,
    })
}
