//! IW7-E: Physics crash-sim <-> game telemetry and deterministic replay bridge.
//!
//! Builds a small vehicle lattice as a real [`crash_sim_core::model::Body`]: a light bumper
//! section, a crush zone of damped crush beams and a stiff two-section cabin. The body flies
//! at the barrier with gravity switched off (a sled-style barrier test) and
//! [`crash_sim_core::Sim`] runs it against a rigid, optionally oblique barrier plane. Every
//! output step records the mass-weighted cabin velocity, the crush, the kinetic and elastic
//! energy and a chained [`crash_sim_core::statehash::Hasher`] digest of every node position
//! and velocity.
//!
//! From the cabin pulse the bridge computes the SAE J211 filtered deceleration pulse
//! ([`crash_sim_core::pulse`]: CFC 60 / CFC 180, delta-v, peak, duration, OLC), the injury
//! criteria ([`crash_sim_core::injury`]: HIC15, HIC36, 3 ms clip, EN 1317 ASI) and the energy
//! balance. The simulation is run twice from scratch and must replay bit-exactly (every
//! sample and the chained state hash).
//!
//! Artifacts (written all-or-nothing into `out_dir/<name>/`, never through a symlink):
//! `telemetry.csv` (per-step game telemetry stream), `pulse_plot.png` (deceleration pulse,
//! raw and CFC 60) and `crash_report.json` (crash telemetry and safety report). All three are
//! published into [`asset_db::AssetDb`] with dependency edges (`pulse_plot -> telemetry`,
//! `crash_report -> telemetry`, `crash_report -> pulse_plot`); the database is staged on a
//! copy and only committed once every file is in place.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use crate::bridge_support::{is_windows_reserved_name, json_quoted};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use crash_sim_core::injury::{self, HicResult};
use crash_sim_core::model::{Body, BodyBeam, Group, Material, Node, Plane as BodyPlane, Velocity};
use crash_sim_core::pulse;
use crash_sim_core::solver::body_step_error;
use crash_sim_core::statehash::Hasher;
use crash_sim_core::{Config, Sim, Vec3};

/// URI scheme/prefix of every artifact this bridge publishes.
pub const URI_PREFIX: &str = "physics://crash_telemetry";
/// Schema id of `crash_report.json`.
pub const REPORT_SCHEMA: &str = "forge.crash_telemetry.report.v1";
/// Provenance tool name recorded in artifact metadata.
pub const BRIDGE_TOOL_NAME: &str = "desktop-studio.crash_telemetry_bridge";
/// Provenance tool version recorded in artifact metadata.
pub const BRIDGE_TOOL_VERSION: &str = "1.0.0";

/// File name of the per-step telemetry CSV.
pub const TELEMETRY_FILE: &str = "telemetry.csv";
/// File name of the crash telemetry and safety report.
pub const REPORT_FILE: &str = "crash_report.json";
/// File name of the deceleration pulse plot.
pub const PLOT_FILE: &str = "pulse_plot.png";

/// Header row of `telemetry.csv`.
pub const TELEMETRY_CSV_HEADER: &str = "step,t_s,cabin_vx_mps,cabin_vy_mps,cabin_vz_mps,accel_x_g,accel_x_g_cfc60,accel_z_g_cfc60,resultant_g_cfc60,crush_m,kinetic_j,elastic_j,dissipated_j,max_beam_strain,state_hash";

/// Longest accepted run name, bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Accepted vehicle mass range (kg).
pub const MASS_RANGE_KG: (f64, f64) = (300.0, 5000.0);
/// Accepted initial speed range (m/s).
pub const SPEED_RANGE_MPS: (f64, f64) = (1.0, 30.0);
/// Accepted barrier obliquity range (degrees, 0 = full frontal).
pub const BARRIER_ANGLE_RANGE_DEG: (f64, f64) = (0.0, 30.0);
/// Accepted bumper-to-barrier gap range (m).
pub const BARRIER_GAP_RANGE_M: (f64, f64) = (0.01, 1.0);
/// Accepted crush-zone stiffness range (kN/m, total over the four crush rails).
pub const CRUSH_STIFFNESS_RANGE_KN_PER_M: (f64, f64) = (100.0, 5000.0);
/// Accepted crush-zone damping ratio range.
pub const DAMPING_RATIO_RANGE: (f64, f64) = (0.0, 0.6);
/// Accepted output step range (s). The upper bound keeps the sample rate above the
/// SAE J211 minimum of 10 x CFC 180.
pub const DT_RANGE_S: (f64, f64) = (1.0e-4, 5.0e-4);
/// Accepted output step count range.
pub const STEPS_RANGE: (usize, usize) = (200, 4000);
/// Accepted simulated duration range (s). At least the 50 ms ASI window.
pub const DURATION_RANGE_S: (f64, f64) = (0.06, 0.5);

/// Fewest physics substeps per output step.
pub const MIN_SUBSTEPS: u32 = 4;
/// Most physics substeps per output step before the spec is refused as unstable.
pub const MAX_SUBSTEPS: u32 = 256;

/// Crush zone length (m): bumper section to cabin front section.
pub const CRUSH_LEN_M: f64 = 1.5;
/// Cabin length (m): cabin front section to rear section.
pub const CABIN_LEN_M: f64 = 2.5;
/// Half width (z) of the vehicle lattice (m).
pub const HALF_WIDTH_M: f64 = 0.8;
/// Bottom and top (y) of the vehicle lattice (m). The ground is never reached (no gravity).
pub const LATTICE_Y_M: (f64, f64) = (0.3, 1.1);
/// Largest elastic crush accepted, as a fraction of [`CRUSH_LEN_M`]. Keeps every beam well
/// inside the simulator's strain limit of 0.5.
pub const CRUSH_CAPACITY_FRACTION: f64 = 0.4;
/// Largest relative growth of total energy over the initial kinetic energy.
pub const ENERGY_GROWTH_TOL: f64 = 0.02;

/// Standard gravity (m/s^2) used to convert to g.
pub const STANDARD_G: f64 = 9.80665;
/// CFC class of the pulse shape and injury channels.
pub const CFC_SHAPE: f64 = 60.0;
/// CFC class of the integrated channels (delta-v, OLC).
pub const CFC_INTEGRAL: f64 = 180.0;
/// Pulse duration threshold (g).
pub const PULSE_THRESHOLD_G: f64 = 1.0;

/// HIC15 limit of the safety verdict.
pub const HIC15_LIMIT: f64 = 700.0;
/// ASI limit of the safety verdict (EN 1317 class C).
pub const ASI_LIMIT: f64 = 1.9;
/// 3 ms clip limit of the safety verdict (g).
pub const CLIP_3MS_LIMIT_G: f64 = 80.0;

/// Pulse plot width (px).
pub const PLOT_WIDTH: u32 = 800;
/// Pulse plot height (px).
pub const PLOT_HEIGHT: u32 = 400;

const NODES_PER_SECTION: usize = 4;
const SECTIONS: usize = 3;
const FRONT_MASS_FRACTION: f64 = 0.08;
const FRAME_STIFFNESS_FACTOR: f64 = 20.0;
const SHEAR_STIFFNESS_FACTOR: f64 = 0.25;
const FRAME_DAMPING_RATIO: f64 = 0.05;
const DELTA_V_REL_TOL: f64 = 0.05;

/// Errors of [`run_crash_telemetry_bridge`] and [`CrashTelemetrySpec::validate`].
#[derive(Debug, Clone, PartialEq)]
pub enum CrashTelemetryError {
    /// A spec field is out of range, not finite or not portable.
    InvalidSpec(String),
    /// The output directory is not a safe path.
    InvalidPath(String),
    /// The crash simulation refused the body or became unstable.
    Simulation(String),
    /// A pulse or injury metric could not be computed.
    Metrics(String),
    /// Two runs of the same spec did not agree bit for bit.
    ReplayMismatch { run_a: u64, run_b: u64 },
    /// The energy balance check failed.
    EnergyBalance(String),
    /// The pulse plot could not be encoded.
    Render(String),
    /// File-system failure (or a refused symlink / non-file target).
    Io { path: String, message: String },
    /// Publishing into the asset database failed.
    AssetDb(String),
}

impl fmt::Display for CrashTelemetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid crash telemetry spec: {m}"),
            Self::InvalidPath(m) => write!(f, "invalid output path: {m}"),
            Self::Simulation(m) => write!(f, "crash simulation failed: {m}"),
            Self::Metrics(m) => write!(f, "crash metrics failed: {m}"),
            Self::ReplayMismatch { run_a, run_b } => write!(
                f,
                "non-deterministic replay: run_a={run_a:016x}, run_b={run_b:016x}"
            ),
            Self::EnergyBalance(m) => write!(f, "energy balance check failed: {m}"),
            Self::Render(m) => write!(f, "pulse plot render failed: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "asset database error: {m}"),
        }
    }
}

impl std::error::Error for CrashTelemetryError {}

type BridgeResult<T> = Result<T, CrashTelemetryError>;

fn invalid(msg: impl Into<String>) -> CrashTelemetryError {
    CrashTelemetryError::InvalidSpec(msg.into())
}

/// Everything needed to run one barrier crash and publish its telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashTelemetrySpec {
    /// Run name: the job directory and URI segment. ASCII letters, digits, `_` and `-`.
    pub name: String,
    /// Total vehicle mass (kg).
    pub vehicle_mass_kg: f64,
    /// Speed toward the barrier at t = 0 (m/s, along +x).
    pub initial_speed_mps: f64,
    /// Barrier obliquity about the vertical axis (degrees, 0 = full frontal).
    pub barrier_angle_deg: f64,
    /// Distance from the leading bumper corner to the barrier at t = 0 (m).
    pub barrier_gap_m: f64,
    /// Total axial stiffness of the four crush rails (kN/m).
    pub crush_stiffness_kn_per_m: f64,
    /// Damping ratio of the crush zone against the whole vehicle mass.
    pub crush_damping_ratio: f64,
    /// Output (telemetry) step (s).
    pub dt: f64,
    /// Number of output steps after t = 0.
    pub steps: usize,
}

impl CrashTelemetrySpec {
    /// A 1500 kg car at 15 m/s (54 km/h) into a rigid frontal barrier, 200 ms at 4 kHz.
    pub fn frontal(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            vehicle_mass_kg: 1500.0,
            initial_speed_mps: 15.0,
            barrier_angle_deg: 0.0,
            barrier_gap_m: 0.05,
            crush_stiffness_kn_per_m: 1000.0,
            crush_damping_ratio: 0.2,
            dt: 2.5e-4,
            steps: 800,
        }
    }

    /// Simulated duration (s).
    pub fn duration_s(&self) -> f64 {
        self.steps as f64 * self.dt
    }

    /// Fail-closed validation of every field. Nothing is simulated or written.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_name(&self.name)?;
        in_range("vehicle_mass_kg", self.vehicle_mass_kg, MASS_RANGE_KG)?;
        in_range("initial_speed_mps", self.initial_speed_mps, SPEED_RANGE_MPS)?;
        in_range(
            "barrier_angle_deg",
            self.barrier_angle_deg,
            BARRIER_ANGLE_RANGE_DEG,
        )?;
        in_range("barrier_gap_m", self.barrier_gap_m, BARRIER_GAP_RANGE_M)?;
        in_range(
            "crush_stiffness_kn_per_m",
            self.crush_stiffness_kn_per_m,
            CRUSH_STIFFNESS_RANGE_KN_PER_M,
        )?;
        in_range(
            "crush_damping_ratio",
            self.crush_damping_ratio,
            DAMPING_RATIO_RANGE,
        )?;
        in_range("dt", self.dt, DT_RANGE_S)?;
        if !(STEPS_RANGE.0..=STEPS_RANGE.1).contains(&self.steps) {
            return Err(invalid(format!(
                "steps {} out of range {}..={}",
                self.steps, STEPS_RANGE.0, STEPS_RANGE.1
            )));
        }
        in_range("duration (steps * dt)", self.duration_s(), DURATION_RANGE_S)?;

        // Elastic crush estimate of the undamped crush zone: the closing speed times
        // sqrt(M / K_eff). Refused before the run when the zone would bottom out.
        let k_eff = crush_axial_stiffness(self);
        let closing = self.initial_speed_mps * self.barrier_angle_deg.to_radians().cos();
        let crush = closing * (self.vehicle_mass_kg / k_eff).sqrt();
        let capacity = CRUSH_CAPACITY_FRACTION * CRUSH_LEN_M;
        if !crush.is_finite() || crush > capacity {
            return Err(invalid(format!(
                "crash energy exceeds the crush zone: estimated crush {crush:.3} m > capacity {capacity:.3} m (lower the speed or mass, or stiffen the crush zone)"
            )));
        }
        Ok(())
    }
}

/// Rejects empty, over-long, path-like, reserved or non-portable names.
pub fn validate_name(name: &str) -> BridgeResult<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(invalid(format!("name must be 1..={MAX_NAME_LEN} bytes")));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid(format!(
            "name {name:?} may only use ASCII letters, digits, '_' and '-'"
        )));
    }
    if name.starts_with('-') {
        return Err(invalid(format!("name {name:?} must not start with '-'")));
    }
    if is_windows_reserved_name(name) {
        return Err(invalid(format!("name {name:?} is a reserved device name")));
    }
    Ok(())
}

fn in_range(what: &str, v: f64, (lo, hi): (f64, f64)) -> BridgeResult<()> {
    if !v.is_finite() {
        return Err(invalid(format!("{what} must be finite, got {v}")));
    }
    if v < lo || v > hi {
        return Err(invalid(format!("{what} {v} out of range [{lo}, {hi}]")));
    }
    Ok(())
}

/// Returns the canonical URI prefix of a run.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

/// SAE J211 filtered deceleration pulse metrics of the cabin.
#[derive(Debug, Clone, PartialEq)]
pub struct PulseMetrics {
    /// Speed change from the CFC 180 integral (m/s, positive).
    pub delta_v_mps: f64,
    /// Speed change measured directly from the cabin velocity (m/s, positive).
    pub measured_delta_v_mps: f64,
    /// Peak CFC 60 deceleration (m/s^2, positive magnitude).
    pub peak_decel_mps2: f64,
    /// Peak CFC 60 deceleration (g).
    pub peak_g: f64,
    /// Time of the CFC 60 peak (s).
    pub peak_time_s: f64,
    /// Peak unfiltered deceleration (g).
    pub raw_peak_g: f64,
    /// Time between the first and last sample at or over [`PULSE_THRESHOLD_G`] (s).
    pub pulse_duration_s: Option<f64>,
    /// Occupant load criterion (m/s^2); None when the occupant never travels 0.3 m.
    pub olc_mps2: Option<f64>,
    /// Cabin x velocity at the end of the run (m/s; negative is rebound).
    pub final_speed_mps: f64,
    /// Rebound restitution `max(0, -v_end) / v0`.
    pub restitution: f64,
    /// Largest dynamic crush of the crush zone (m).
    pub max_crush_m: f64,
    /// First contact time of any node with the barrier (s).
    pub first_contact_s: Option<f64>,
}

/// Injury criteria on the CFC 60 cabin resultant.
#[derive(Debug, Clone, PartialEq)]
pub struct InjuryMetrics {
    pub hic15: f64,
    pub hic15_window_s: (f64, f64),
    pub hic36: f64,
    pub hic36_window_s: (f64, f64),
    pub clip_3ms_g: f64,
    pub asi: f64,
    /// EN 1317 impact severity class (`A`, `B`, `C`) or `exceeds`.
    pub asi_class: &'static str,
}

/// Energy balance of the run (J).
#[derive(Debug, Clone, PartialEq)]
pub struct EnergyBalance {
    pub initial_kinetic_j: f64,
    pub final_kinetic_j: f64,
    pub final_elastic_j: f64,
    pub peak_elastic_j: f64,
    /// Energy removed by damping and barrier contact: initial minus final total.
    pub dissipated_j: f64,
    /// Largest `(E(t) - E0) / E0` over the run.
    pub max_energy_growth_rel: f64,
}

/// Bit-exact replay verification of two independent runs.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayVerification {
    pub run_a_hash: u64,
    pub run_b_hash: u64,
    pub samples_compared: usize,
    pub bit_exact: bool,
}

/// One published artifact.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashArtifact {
    pub role: &'static str,
    pub file: &'static str,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Structured result of [`run_crash_telemetry_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct CrashTelemetryReport {
    pub name: String,
    pub job_dir: PathBuf,
    pub substeps: u32,
    pub node_count: usize,
    pub beam_count: usize,
    /// Telemetry rows (steps + 1).
    pub sample_count: usize,
    pub duration_s: f64,
    pub pulse: PulseMetrics,
    pub injury: InjuryMetrics,
    pub energy: EnergyBalance,
    pub replay: ReplayVerification,
    /// HIC15, ASI and 3 ms clip all within their limits.
    pub safety_passed: bool,
    pub artifacts: Vec<CrashArtifact>,
    pub telemetry_csv: String,
    pub report_json: String,
}

impl CrashTelemetryReport {
    /// The artifact with this role, if published.
    pub fn artifact(&self, role: &str) -> Option<&CrashArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

// ------------------------------------------------------------------ body

/// Axial (x) stiffness of the crush zone in N/m, summed over every crush beam as
/// `k (dx / L)^2`.
fn crush_axial_stiffness(spec: &CrashTelemetrySpec) -> f64 {
    let (_, _, rail, shear) = beam_rates(spec);
    let side_y = LATTICE_Y_M.1 - LATTICE_Y_M.0;
    let side_z = 2.0 * HALF_WIDTH_M;
    let cos2 = |side: f64| CRUSH_LEN_M * CRUSH_LEN_M / (CRUSH_LEN_M * CRUSH_LEN_M + side * side);
    // Four rails, then two crossed diagonals on each of the two y-faces and two z-faces.
    4.0 * rail + 2.0 * 2.0 * shear * (cos2(side_y) + cos2(side_z))
}

/// (rail damping, frame damping, rail stiffness, shear stiffness) for the spec.
fn beam_rates(spec: &CrashTelemetrySpec) -> (f64, f64, f64, f64) {
    let k_total = spec.crush_stiffness_kn_per_m * 1000.0;
    let rail = k_total / 4.0;
    let shear = SHEAR_STIFFNESS_FACTOR * rail;
    let rail_c = 2.0 * spec.crush_damping_ratio * (k_total * spec.vehicle_mass_kg).sqrt() / 4.0;
    let frame_k = FRAME_STIFFNESS_FACTOR * rail;
    let front_node_mass = spec.vehicle_mass_kg * FRONT_MASS_FRACTION / NODES_PER_SECTION as f64;
    let frame_c = 2.0 * FRAME_DAMPING_RATIO * (frame_k * front_node_mass).sqrt();
    (rail_c, frame_c, rail, shear)
}

fn node_id(section: usize, corner: usize) -> u32 {
    (section * NODES_PER_SECTION + corner) as u32 + 1
}

fn section_x(section: usize) -> f64 {
    match section {
        0 => 0.0,
        1 => -CRUSH_LEN_M,
        _ => -CRUSH_LEN_M - CABIN_LEN_M,
    }
}

fn corner_yz(corner: usize) -> (f64, f64) {
    let (y0, y1) = LATTICE_Y_M;
    match corner {
        0 => (y0, -HALF_WIDTH_M),
        1 => (y0, HALF_WIDTH_M),
        2 => (y1, HALF_WIDTH_M),
        _ => (y1, -HALF_WIDTH_M),
    }
}

/// Builds the vehicle lattice and the barrier plane as a crash-sim body.
fn build_body(spec: &CrashTelemetrySpec) -> Body {
    let (rail_c, frame_c, rail_k, shear_k) = beam_rates(spec);
    let frame_k = FRAME_STIFFNESS_FACTOR * rail_k;
    let materials = vec![
        material("crush_rail", rail_k, rail_c),
        material("crush_shear", shear_k, 0.0),
        material("frame", frame_k, frame_c),
    ];

    let front_mass = spec.vehicle_mass_kg * FRONT_MASS_FRACTION / NODES_PER_SECTION as f64;
    let cabin_mass = spec.vehicle_mass_kg * (1.0 - FRONT_MASS_FRACTION)
        / ((SECTIONS - 1) * NODES_PER_SECTION) as f64;
    let mut nodes = Vec::with_capacity(SECTIONS * NODES_PER_SECTION);
    for s in 0..SECTIONS {
        for c in 0..NODES_PER_SECTION {
            let (y, z) = corner_yz(c);
            nodes.push(Node {
                id: node_id(s, c),
                pos: Vec3::new(section_x(s), y, z),
                mass: if s == 0 { front_mass } else { cabin_mass },
            });
        }
    }
    let pos_of = |id: u32| nodes[(id - 1) as usize].pos;

    let mut beams = Vec::new();
    let mut beam = |a: u32, b: u32, material: &str| {
        let rest = (pos_of(a) - pos_of(b)).length();
        beams.push(BodyBeam {
            a,
            b,
            material: material.to_string(),
            rest,
        });
    };
    // Section rings with both diagonals.
    for s in 0..SECTIONS {
        for c in 0..NODES_PER_SECTION {
            beam(
                node_id(s, c),
                node_id(s, (c + 1) % NODES_PER_SECTION),
                "frame",
            );
        }
        beam(node_id(s, 0), node_id(s, 2), "frame");
        beam(node_id(s, 1), node_id(s, 3), "frame");
    }
    // Bays between sections: rails plus crossed side-face diagonals.
    for s in 0..SECTIONS - 1 {
        let (rail, shear) = if s == 0 {
            ("crush_rail", "crush_shear")
        } else {
            ("frame", "frame")
        };
        for c in 0..NODES_PER_SECTION {
            let n = (c + 1) % NODES_PER_SECTION;
            beam(node_id(s, c), node_id(s + 1, c), rail);
            beam(node_id(s, c), node_id(s + 1, n), shear);
            beam(node_id(s, n), node_id(s + 1, c), shear);
        }
    }

    let all: Vec<u32> = nodes.iter().map(|n| n.id).collect();
    let angle = spec.barrier_angle_deg.to_radians();
    // The plane passes `barrier_gap_m` ahead of the leading (z = -half width) bumper corner,
    // measured along its normal; the normal points back at the vehicle.
    let normal = Vec3::new(-angle.cos(), 0.0, angle.sin());
    let point = Vec3::new(spec.barrier_gap_m / angle.cos(), 0.0, -HALF_WIDTH_M);

    Body {
        materials,
        solids: Vec::new(),
        nodes,
        beams,
        tets: Vec::new(),
        welds: Vec::new(),
        cuts: Vec::new(),
        seams: Vec::new(),
        voronoi: None,
        groups: vec![Group {
            name: "vehicle".to_string(),
            nodes: all,
        }],
        velocities: vec![Velocity {
            group: "vehicle".to_string(),
            velocity: Vec3::new(spec.initial_speed_mps, 0.0, 0.0),
        }],
        wheels: Vec::new(),
        suspensions: Vec::new(),
        tyres: Vec::new(),
        controls: None,
        planes: vec![BodyPlane { point, normal }],
    }
}

fn material(name: &str, stiffness: f64, damping: f64) -> Material {
    Material {
        name: name.to_string(),
        stiffness,
        damping,
        yield_strain: None,
        break_strain: None,
        unload_return: None,
        fail_force: None,
    }
}

/// Smallest substep count (at least [`MIN_SUBSTEPS`]) that meets the body's step limit.
fn choose_substeps(spec: &CrashTelemetrySpec, body: &Body) -> BridgeResult<u32> {
    let built = body.build();
    for s in MIN_SUBSTEPS..=MAX_SUBSTEPS {
        if body_step_error(spec.dt / f64::from(s), &built.beams, &built.mass).is_none() {
            return Ok(s);
        }
    }
    Err(invalid(format!(
        "no stable physics step with up to {MAX_SUBSTEPS} substeps at dt = {} s (lower dt or the crush stiffness, or raise the mass)",
        spec.dt
    )))
}

// ------------------------------------------------------------- simulation

/// One telemetry row before the derived (acceleration) columns.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Frame {
    t: f64,
    cabin_vel: [f64; 3],
    crush_m: f64,
    kinetic_j: f64,
    elastic_j: f64,
    max_strain: f64,
    hash: u64,
}

struct SimRun {
    frames: Vec<Frame>,
    first_contact_s: Option<f64>,
    node_count: usize,
    beam_count: usize,
}

impl SimRun {
    fn final_hash(&self) -> u64 {
        self.frames.last().map_or(0, |f| f.hash)
    }
}

fn simulate(spec: &CrashTelemetrySpec, substeps: u32) -> BridgeResult<SimRun> {
    let body = build_body(spec);
    let cfg = Config {
        duration: spec.duration_s(),
        dt: spec.dt,
        substeps,
        drop_height: 0.0,
        tilt: false,
        edge: 1.0,
        gravity: 0.0,
    };
    let mut sim = Sim::from_body(cfg, &body).map_err(CrashTelemetryError::Simulation)?;
    if sim.first_contact_s.is_some() {
        return Err(CrashTelemetryError::Simulation(
            "the vehicle starts in contact with the barrier".into(),
        ));
    }
    let mut hasher = Hasher::new();
    let mut frames = Vec::with_capacity(spec.steps + 1);
    frames.push(capture(&sim, &mut hasher, 0)?);
    for step in 1..=spec.steps {
        sim.advance();
        sim.check().map_err(|e| {
            CrashTelemetryError::Simulation(format!("unstable at step {step}: {e}"))
        })?;
        frames.push(capture(&sim, &mut hasher, step as u64)?);
    }
    Ok(SimRun {
        frames,
        first_contact_s: sim.first_contact_s,
        node_count: sim.pos.len(),
        beam_count: sim.beams.len(),
    })
}

fn capture(sim: &Sim, hasher: &mut Hasher, step: u64) -> BridgeResult<Frame> {
    let hash_err = |e| CrashTelemetryError::Simulation(format!("state hash at step {step}: {e}"));
    hasher.write_u64(step);
    for (p, v) in sim.pos.iter().zip(&sim.vel) {
        hasher
            .write_slice_f64(&[p.x, p.y, p.z, v.x, v.y, v.z])
            .map_err(hash_err)?;
    }

    let cabin = NODES_PER_SECTION..sim.pos.len();
    let mut m_sum = 0.0;
    let mut mv = [0.0; 3];
    for i in cabin {
        let m = sim.mass[i];
        m_sum += m;
        mv[0] += m * sim.vel[i].x;
        mv[1] += m * sim.vel[i].y;
        mv[2] += m * sim.vel[i].z;
    }
    let cabin_vel = [mv[0] / m_sum, mv[1] / m_sum, mv[2] / m_sum];

    let centroid_x = |section: usize| {
        let base = section * NODES_PER_SECTION;
        sim.pos[base..base + NODES_PER_SECTION]
            .iter()
            .map(|p| p.x)
            .sum::<f64>()
            / NODES_PER_SECTION as f64
    };
    let crush_m = CRUSH_LEN_M - (centroid_x(0) - centroid_x(1));

    let kinetic_j: f64 = sim
        .vel
        .iter()
        .zip(&sim.mass)
        .map(|(v, m)| 0.5 * m * v.dot(*v))
        .sum();
    let (total, max_strain) = sim.total_energy_and_strain();
    let frame = Frame {
        t: step as f64 * sim.cfg.dt,
        cabin_vel,
        crush_m,
        kinetic_j,
        elastic_j: total - kinetic_j,
        max_strain,
        hash: hasher.finish(),
    };
    let finite = [
        frame.cabin_vel[0],
        frame.cabin_vel[1],
        frame.cabin_vel[2],
        frame.crush_m,
        frame.kinetic_j,
        frame.elastic_j,
        frame.max_strain,
    ]
    .iter()
    .all(|v| v.is_finite());
    if !finite {
        return Err(CrashTelemetryError::Simulation(format!(
            "non-finite telemetry at step {step}"
        )));
    }
    Ok(frame)
}

fn frames_bit_equal(a: &[Frame], b: &[Frame]) -> bool {
    let bits = |f: &Frame| {
        [
            f.t.to_bits(),
            f.cabin_vel[0].to_bits(),
            f.cabin_vel[1].to_bits(),
            f.cabin_vel[2].to_bits(),
            f.crush_m.to_bits(),
            f.kinetic_j.to_bits(),
            f.elastic_j.to_bits(),
            f.max_strain.to_bits(),
            f.hash,
        ]
    };
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| bits(x) == bits(y))
}

// ---------------------------------------------------------------- metrics

struct Channels {
    ax_raw: Vec<f64>,
    ax60: Vec<f64>,
    ay60: Vec<f64>,
    az60: Vec<f64>,
    ax180: Vec<f64>,
    resultant_g60: Vec<f64>,
}

fn metrics_err(stage: &'static str) -> impl Fn(String) -> CrashTelemetryError {
    move |e| CrashTelemetryError::Metrics(format!("{stage}: {e}"))
}

fn channels(frames: &[Frame], dt: f64) -> BridgeResult<Channels> {
    let accel = |axis: usize| -> Vec<f64> {
        let mut a = Vec::with_capacity(frames.len());
        a.push(0.0);
        for w in frames.windows(2) {
            a.push((w[1].cabin_vel[axis] - w[0].cabin_vel[axis]) / dt);
        }
        a
    };
    let filter = |samples: &[f64], cfc: f64, stage: &'static str| {
        pulse::cfc_filter(samples, dt, cfc).map_err(|e| metrics_err(stage)(e.to_string()))
    };
    let ax_raw = accel(0);
    let ay_raw = accel(1);
    let az_raw = accel(2);
    let ax60 = filter(&ax_raw, CFC_SHAPE, "cfc60 x")?;
    let ay60 = filter(&ay_raw, CFC_SHAPE, "cfc60 y")?;
    let az60 = filter(&az_raw, CFC_SHAPE, "cfc60 z")?;
    let ax180 = filter(&ax_raw, CFC_INTEGRAL, "cfc180 x")?;
    let resultant_g60: Vec<f64> = ax60
        .iter()
        .zip(&ay60)
        .zip(&az60)
        .map(|((x, y), z)| (x * x + y * y + z * z).sqrt() / STANDARD_G)
        .collect();
    let all = [&ax_raw, &ax60, &ay60, &az60, &ax180, &resultant_g60];
    if all.iter().any(|ch| ch.iter().any(|v| !v.is_finite())) {
        return Err(CrashTelemetryError::Metrics(
            "non-finite acceleration channel".into(),
        ));
    }
    Ok(Channels {
        ax_raw,
        ax60,
        ay60,
        az60,
        ax180,
        resultant_g60,
    })
}

fn pulse_metrics(
    spec: &CrashTelemetrySpec,
    run: &SimRun,
    ch: &Channels,
) -> BridgeResult<PulseMetrics> {
    let dt = spec.dt;
    let v0 = spec.initial_speed_mps;
    let perr = |stage: &'static str| move |e: pulse::PulseError| metrics_err(stage)(e.to_string());
    let delta_v_mps = -pulse::delta_v(&ch.ax180, dt).map_err(perr("delta-v"))?;
    let (pk, peak_time_s) = pulse::peak(&ch.ax60, dt).map_err(perr("peak"))?;
    let (raw_pk, _) = pulse::peak(&ch.ax_raw, dt).map_err(perr("raw peak"))?;
    let below: Vec<f64> = ch.ax60.iter().map(|v| v.min(0.0)).collect();
    let pulse_duration_s =
        pulse::duration(&below, dt, PULSE_THRESHOLD_G * STANDARD_G).map_err(perr("duration"))?;
    let olc_mps2 = pulse::olc(&ch.ax180, dt, v0).map_err(perr("olc"))?;

    let first = run.frames.first().map_or(v0, |f| f.cabin_vel[0]);
    let final_speed_mps = run.frames.last().map_or(v0, |f| f.cabin_vel[0]);
    let measured_delta_v_mps = first - final_speed_mps;
    let max_crush_m = run.frames.iter().map(|f| f.crush_m).fold(0.0_f64, f64::max);
    let peak_decel_mps2 = (-pk).max(0.0);
    Ok(PulseMetrics {
        delta_v_mps,
        measured_delta_v_mps,
        peak_decel_mps2,
        peak_g: peak_decel_mps2 / STANDARD_G,
        peak_time_s,
        raw_peak_g: (-raw_pk).max(0.0) / STANDARD_G,
        pulse_duration_s,
        olc_mps2,
        final_speed_mps,
        restitution: (-final_speed_mps).max(0.0) / v0,
        max_crush_m,
        first_contact_s: run.first_contact_s,
    })
}

fn injury_metrics(spec: &CrashTelemetrySpec, ch: &Channels) -> BridgeResult<InjuryMetrics> {
    let dt = spec.dt;
    let ierr =
        |stage: &'static str| move |e: injury::InjuryError| metrics_err(stage)(e.to_string());
    let window = |h: &HicResult| (h.t1, h.t2);
    let h15 = injury::hic15(&ch.resultant_g60, dt).map_err(ierr("hic15"))?;
    let h36 = injury::hic36(&ch.resultant_g60, dt).map_err(ierr("hic36"))?;
    let clip = injury::clip_3ms(&ch.resultant_g60, dt).map_err(ierr("clip 3 ms"))?;
    let g = |v: &[f64]| -> Vec<f64> { v.iter().map(|a| a / STANDARD_G).collect() };
    // The bridge's y axis is vertical and z is lateral; EN 1317 ASI takes
    // (longitudinal, lateral / 9 g, vertical / 10 g).
    let asi = injury::asi(&g(&ch.ax60), &g(&ch.az60), &g(&ch.ay60), dt).map_err(ierr("asi"))?;
    let asi_class = if asi <= 1.0 {
        "A"
    } else if asi <= 1.4 {
        "B"
    } else if asi <= 1.9 {
        "C"
    } else {
        "exceeds"
    };
    Ok(InjuryMetrics {
        hic15: h15.hic,
        hic15_window_s: window(&h15),
        hic36: h36.hic,
        hic36_window_s: window(&h36),
        clip_3ms_g: clip,
        asi,
        asi_class,
    })
}

fn energy_balance(run: &SimRun) -> BridgeResult<EnergyBalance> {
    let (Some(first), Some(last)) = (run.frames.first(), run.frames.last()) else {
        return Err(CrashTelemetryError::EnergyBalance("no frames".into()));
    };
    let e0 = first.kinetic_j + first.elastic_j;
    if !(e0.is_finite() && e0 > 0.0) {
        return Err(CrashTelemetryError::EnergyBalance(format!(
            "initial energy {e0} must be finite and > 0"
        )));
    }
    let mut max_growth = f64::NEG_INFINITY;
    let mut peak_elastic = 0.0_f64;
    for f in &run.frames {
        max_growth = max_growth.max((f.kinetic_j + f.elastic_j - e0) / e0);
        peak_elastic = peak_elastic.max(f.elastic_j);
    }
    if max_growth > ENERGY_GROWTH_TOL {
        return Err(CrashTelemetryError::EnergyBalance(format!(
            "total energy grew by {:.3}% over the initial kinetic energy (limit {:.1}%)",
            max_growth * 100.0,
            ENERGY_GROWTH_TOL * 100.0
        )));
    }
    let e_end = last.kinetic_j + last.elastic_j;
    Ok(EnergyBalance {
        initial_kinetic_j: first.kinetic_j,
        final_kinetic_j: last.kinetic_j,
        final_elastic_j: last.elastic_j,
        peak_elastic_j: peak_elastic,
        dissipated_j: e0 - e_end,
        max_energy_growth_rel: max_growth,
    })
}

// -------------------------------------------------------------- artifacts

fn telemetry_csv(run: &SimRun, ch: &Channels, e0: f64) -> String {
    let mut o = String::with_capacity(run.frames.len() * 180);
    o.push_str(TELEMETRY_CSV_HEADER);
    o.push('\n');
    for (i, f) in run.frames.iter().enumerate() {
        let _ = writeln!(
            o,
            "{i},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.3},{:.3},{:.3},{:.6},{:016x}",
            f.t,
            f.cabin_vel[0],
            f.cabin_vel[1],
            f.cabin_vel[2],
            ch.ax_raw[i] / STANDARD_G,
            ch.ax60[i] / STANDARD_G,
            ch.az60[i] / STANDARD_G,
            ch.resultant_g60[i],
            f.crush_m,
            f.kinetic_j,
            f.elastic_j,
            e0 - f.kinetic_j - f.elastic_j,
            f.max_strain,
            f.hash
        );
    }
    o
}

/// Renders the deceleration pulse (raw in light blue, CFC 60 in dark red) as RGBA.
fn render_pulse_plot(dt: f64, raw_g: &[f64], cfc_g: &[f64], peak: (f64, f64)) -> Vec<u8> {
    const MARGIN: i64 = 32;
    let (w, h) = (i64::from(PLOT_WIDTH), i64::from(PLOT_HEIGHT));
    let mut px = [250u8, 250, 248, 255].repeat((w * h) as usize);
    let n = raw_g.len().max(2);
    let t_end = (n - 1) as f64 * dt;
    let lo = raw_g
        .iter()
        .chain(cfc_g)
        .fold(0.0_f64, |a, &v| a.min(v))
        .min(-1.0);
    let hi = raw_g
        .iter()
        .chain(cfc_g)
        .fold(0.0_f64, |a, &v| a.max(v))
        .max(1.0);
    let pad = (hi - lo) * 0.05;
    let (lo, hi) = (lo - pad, hi + pad);
    let plot_w = (w - 2 * MARGIN) as f64;
    let plot_h = (h - 2 * MARGIN) as f64;
    let to_x = |t: f64| MARGIN + ((t / t_end) * plot_w).round() as i64;
    let to_y = |g: f64| MARGIN + (((hi - g) / (hi - lo)) * plot_h).round() as i64;

    let mut put = |x: i64, y: i64, c: [u8; 4]| {
        if (0..w).contains(&x) && (0..h).contains(&y) {
            let i = ((y * w + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&c);
        }
    };
    let grid = [222, 222, 218, 255];
    // 10 g grid lines and 20 ms time ticks.
    let mut g = (lo / 10.0).ceil() * 10.0;
    while g <= hi {
        let y = to_y(g);
        for x in MARGIN..=w - MARGIN {
            put(x, y, grid);
        }
        g += 10.0;
    }
    let mut t = 0.0;
    while t <= t_end + 1e-12 {
        let x = to_x(t);
        for y in MARGIN..=h - MARGIN {
            put(x, y, grid);
        }
        t += 0.02;
    }
    let axis = [90, 90, 90, 255];
    let y0 = to_y(0.0);
    for x in MARGIN..=w - MARGIN {
        put(x, y0, axis);
    }
    for y in MARGIN..=h - MARGIN {
        put(MARGIN, y, axis);
    }

    let mut polyline = |series: &[f64], color: [u8; 4]| {
        for (i, pair) in series.windows(2).enumerate() {
            let (x0, y0) = (to_x(i as f64 * dt), to_y(pair[0]));
            let (x1, y1) = (to_x((i + 1) as f64 * dt), to_y(pair[1]));
            draw_line(x0, y0, x1, y1, &mut put, color);
        }
    };
    polyline(raw_g, [150, 190, 235, 255]);
    polyline(cfc_g, [170, 20, 30, 255]);

    // Peak marker: a cross at the CFC 60 peak.
    let (pt, pg) = peak;
    let (cx, cy) = (to_x(pt), to_y(pg));
    let mark = [20, 20, 20, 255];
    for d in -6..=6 {
        put(cx + d, cy + d, mark);
        put(cx + d, cy - d, mark);
    }
    px
}

fn draw_line(
    mut x0: i64,
    mut y0: i64,
    x1: i64,
    y1: i64,
    put: &mut impl FnMut(i64, i64, [u8; 4]),
    color: [u8; 4],
) {
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        put(x0, y0, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

fn jnum(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "null".to_string()
    }
}

fn jopt(v: Option<f64>) -> String {
    v.map_or_else(|| "null".to_string(), jnum)
}

struct ReportInputs<'a> {
    spec: &'a CrashTelemetrySpec,
    substeps: u32,
    node_count: usize,
    beam_count: usize,
    pulse: &'a PulseMetrics,
    injury: &'a InjuryMetrics,
    energy: &'a EnergyBalance,
    replay: &'a ReplayVerification,
    safety_passed: bool,
    telemetry: (&'a str, usize),
    plot: (&'a str, usize),
}

fn report_json(r: &ReportInputs<'_>) -> String {
    let s = r.spec;
    let p = r.pulse;
    let i = r.injury;
    let e = r.energy;
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_quoted(REPORT_SCHEMA));
    let _ = writeln!(o, "  \"tool\": {},", json_quoted(BRIDGE_TOOL_NAME));
    let _ = writeln!(
        o,
        "  \"tool_version\": {},",
        json_quoted(BRIDGE_TOOL_VERSION)
    );
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&s.name));
    let _ = writeln!(
        o,
        "  \"spec\": {{\"vehicle_mass_kg\": {}, \"initial_speed_mps\": {}, \"barrier_angle_deg\": {}, \"barrier_gap_m\": {}, \"crush_stiffness_kn_per_m\": {}, \"crush_damping_ratio\": {}, \"dt_s\": {}, \"steps\": {}, \"duration_s\": {}}},",
        jnum(s.vehicle_mass_kg),
        jnum(s.initial_speed_mps),
        jnum(s.barrier_angle_deg),
        jnum(s.barrier_gap_m),
        jnum(s.crush_stiffness_kn_per_m),
        jnum(s.crush_damping_ratio),
        jnum(s.dt),
        s.steps,
        jnum(s.duration_s())
    );
    let _ = writeln!(
        o,
        "  \"simulation\": {{\"engine\": \"crash_sim_core::Sim\", \"substeps\": {}, \"nodes\": {}, \"beams\": {}, \"gravity_mps2\": 0, \"crush_len_m\": {}, \"cabin_len_m\": {}}},",
        r.substeps,
        r.node_count,
        r.beam_count,
        jnum(CRUSH_LEN_M),
        jnum(CABIN_LEN_M)
    );
    let _ = writeln!(
        o,
        "  \"pulse\": {{\"cfc_shape\": {}, \"cfc_integral\": {}, \"delta_v_mps\": {}, \"measured_delta_v_mps\": {}, \"peak_decel_mps2\": {}, \"peak_g\": {}, \"peak_time_s\": {}, \"raw_peak_g\": {}, \"pulse_duration_s\": {}, \"olc_mps2\": {}, \"final_speed_mps\": {}, \"restitution\": {}, \"max_crush_m\": {}, \"first_contact_s\": {}}},",
        jnum(CFC_SHAPE),
        jnum(CFC_INTEGRAL),
        jnum(p.delta_v_mps),
        jnum(p.measured_delta_v_mps),
        jnum(p.peak_decel_mps2),
        jnum(p.peak_g),
        jnum(p.peak_time_s),
        jnum(p.raw_peak_g),
        jopt(p.pulse_duration_s),
        jopt(p.olc_mps2),
        jnum(p.final_speed_mps),
        jnum(p.restitution),
        jnum(p.max_crush_m),
        jopt(p.first_contact_s)
    );
    let _ = writeln!(
        o,
        "  \"injury\": {{\"hic15\": {}, \"hic15_window_s\": [{}, {}], \"hic36\": {}, \"hic36_window_s\": [{}, {}], \"clip_3ms_g\": {}, \"asi\": {}, \"asi_class\": {}}},",
        jnum(i.hic15),
        jnum(i.hic15_window_s.0),
        jnum(i.hic15_window_s.1),
        jnum(i.hic36),
        jnum(i.hic36_window_s.0),
        jnum(i.hic36_window_s.1),
        jnum(i.clip_3ms_g),
        jnum(i.asi),
        json_quoted(i.asi_class)
    );
    let _ = writeln!(
        o,
        "  \"energy\": {{\"initial_kinetic_j\": {}, \"final_kinetic_j\": {}, \"final_elastic_j\": {}, \"peak_elastic_j\": {}, \"dissipated_j\": {}, \"max_energy_growth_rel\": {}}},",
        jnum(e.initial_kinetic_j),
        jnum(e.final_kinetic_j),
        jnum(e.final_elastic_j),
        jnum(e.peak_elastic_j),
        jnum(e.dissipated_j),
        jnum(e.max_energy_growth_rel)
    );
    let _ = writeln!(
        o,
        "  \"replay\": {{\"hash\": \"fnv1a64\", \"run_a\": \"{:016x}\", \"run_b\": \"{:016x}\", \"samples_compared\": {}, \"bit_exact\": {}}},",
        r.replay.run_a_hash, r.replay.run_b_hash, r.replay.samples_compared, r.replay.bit_exact
    );
    let _ = writeln!(
        o,
        "  \"safety\": {{\"hic15_limit\": {}, \"asi_limit\": {}, \"clip_3ms_limit_g\": {}, \"passed\": {}}},",
        jnum(HIC15_LIMIT),
        jnum(ASI_LIMIT),
        jnum(CLIP_3MS_LIMIT_G),
        r.safety_passed
    );
    let _ = writeln!(
        o,
        "  \"artifacts\": [{{\"role\": \"telemetry\", \"file\": {}, \"bytes\": {}, \"sha256\": {}}}, {{\"role\": \"pulse_plot\", \"file\": {}, \"bytes\": {}, \"sha256\": {}}}]",
        json_quoted(TELEMETRY_FILE),
        r.telemetry.1,
        json_quoted(r.telemetry.0),
        json_quoted(PLOT_FILE),
        r.plot.1,
        json_quoted(r.plot.0)
    );
    o.push_str("}\n");
    o
}

// ---------------------------------------------------------------- file I/O

fn io_err(path: &Path, e: std::io::Error) -> CrashTelemetryError {
    CrashTelemetryError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> CrashTelemetryError {
    CrashTelemetryError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Refuses an empty, non-UTF-8, `..`-containing or control-character output path, then
/// rebuilds it from its components (dropping trailing `/` and `/.`, which would make
/// `lstat` resolve a final symlink).
fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
    let Some(text) = out_dir.to_str() else {
        return Err(CrashTelemetryError::InvalidPath(
            "output directory is not valid UTF-8".into(),
        ));
    };
    if text.is_empty() {
        return Err(CrashTelemetryError::InvalidPath(
            "output directory is empty".into(),
        ));
    }
    if text.chars().any(char::is_control) {
        return Err(CrashTelemetryError::InvalidPath(format!(
            "output directory {text:?} contains control characters"
        )));
    }
    if out_dir.components().any(|c| c == Component::ParentDir) {
        return Err(CrashTelemetryError::InvalidPath(format!(
            "output directory {text:?} must not contain '..'"
        )));
    }
    let normalized: PathBuf = out_dir.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(CrashTelemetryError::InvalidPath(
            "output directory is empty".into(),
        ));
    }
    Ok(normalized)
}

/// `symlink_metadata` of `path` without following links, `None` if absent.
fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    let path: PathBuf = path.components().collect();
    match std::fs::symlink_metadata(&path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&path, e)),
    }
}

/// Fails unless `path` is a real directory (not a symlink to one).
fn require_real_dir(path: &Path, meta: &std::fs::Metadata) -> BridgeResult<()> {
    if meta.file_type().is_symlink() {
        return Err(io_msg(
            path,
            "refusing to use a symbolic link as a directory",
        ));
    }
    if !meta.is_dir() {
        return Err(io_msg(path, "exists and is not a directory"));
    }
    Ok(())
}

/// Fails if `path` or any of its existing ancestors is a symlink or not a directory.
fn require_real_ancestors(path: &Path) -> BridgeResult<()> {
    for anc in path.ancestors() {
        if anc.as_os_str().is_empty() {
            break;
        }
        match lstat(anc)? {
            Some(meta) => require_real_dir(anc, &meta)?,
            None => return Err(io_msg(anc, "vanished while checking ancestors")),
        }
    }
    Ok(())
}

/// Creates `dir` and any missing parents one level at a time. The deepest existing
/// ancestor and every directory above it must be real directories (never a symlink), so
/// nothing is ever created through a symlinked ancestor, and every component created here
/// must end up a real directory too.
fn create_real_dir_all(dir: &Path) -> BridgeResult<()> {
    let mut missing: Vec<&Path> = Vec::new();
    let mut cur = dir;
    loop {
        match lstat(cur)? {
            Some(_) => {
                require_real_ancestors(cur)?;
                break;
            }
            None => {
                missing.push(cur);
                match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cur = p,
                    _ => break,
                }
            }
        }
    }
    for d in missing.into_iter().rev() {
        match std::fs::create_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_err(d, e)),
        }
        match lstat(d)? {
            Some(meta) => require_real_dir(d, &meta)?,
            None => return Err(io_msg(d, "vanished after creation")),
        }
    }
    Ok(())
}

/// Creates a fresh, uniquely named staging directory inside `out_dir`.
fn create_staging_dir(out_dir: &Path, name: &str) -> BridgeResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = out_dir.join(format!(".{name}.staging-{pid}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(&dir, e)),
        }
    }
    Err(io_msg(
        out_dir,
        "could not create a unique staging directory",
    ))
}

/// The stage can also contain an un-restored original, or a file deposited
/// independently during publication. Clean up only entries we still own.
#[derive(Clone)]
struct TrackedFile {
    id: foundation::file_id::FileId,
    meta: std::fs::Metadata,
}

impl TrackedFile {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self { id, meta })
    }
}

#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, TrackedFile>,
    previous: bool,
    retain: bool,
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> BridgeResult<()> {
        let changed = || io_msg(path, "staging file missing or changed");
        let ours = self.files.get(path).ok_or_else(changed)?;
        let _ = lstat(path)?.ok_or_else(changed)?;
        let current = TrackedFile::from_path(path).map_err(|_| changed())?;
        if ours.id != current.id
            || !current.meta.is_file()
            || ours.meta.len() != current.meta.len()
            || ours.meta.modified().ok() != current.meta.modified().ok()
        {
            return Err(changed());
        }
        Ok(())
    }

    fn finish(&self, staging: &Path) -> BridgeResult<()> {
        if self.retain {
            return Ok(());
        }
        require_real_ancestors(staging)?;
        let backup = staging.join(".previous");
        if self.previous {
            require_real_ancestors(&backup)?;
        }
        for file in self.files.keys() {
            if lstat(file)?.is_some() {
                self.check_file(file)?;
                std::fs::remove_file(file).map_err(|e| io_err(file, e))?;
            }
        }
        if self.previous {
            std::fs::remove_dir(&backup).map_err(|e| io_err(&backup, e))?;
        }
        std::fs::remove_dir(staging).map_err(|e| io_err(staging, e))
    }
}

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> BridgeResult<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_err(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    drop(f);
    if lstat(path)?.is_some()
        && let Ok(entry) = TrackedFile::from_path(path)
    {
        cleanup.files.insert(path.to_owned(), entry);
    }
    written.map_err(|e| io_err(path, e))
}

/// Writes `files` into `job_dir` (inside `out_dir`) all-or-nothing, never through a symlink.
///
/// Every file is first written into a private staging directory. A fresh job directory is
/// renamed into place in one step; in an existing one each target is swapped in by rename
/// with the previous file kept as a backup. If restoration fails, keep the backup and
/// report its path alongside the original error.
fn write_artifacts_atomically(
    out_dir: &Path,
    job_dir: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> BridgeResult<()> {
    create_real_dir_all(out_dir)?;
    let job_exists = match lstat(job_dir)? {
        Some(meta) => {
            require_real_dir(job_dir, &meta)?;
            true
        }
        None => false,
    };
    if job_exists {
        for (file, _) in files {
            let target = job_dir.join(file);
            if let Some(meta) = lstat(&target)? {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
            }
        }
    }
    let staging = create_staging_dir(out_dir, name)?;
    let mut cleanup = StageCleanup::default();
    let mut result = stage_and_commit(&staging, job_dir, job_exists, files, &mut cleanup);
    // A successful fresh rename has already consumed the stage. Do not touch
    // that name again, even if another writer immediately reuses it.
    if (job_exists || result.is_err())
        && let Err(error) = cleanup.finish(&staging)
    {
        if let Err(CrashTelemetryError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Crash telemetry published, cleanup failed: {error}"
            );
        }
    }
    result
}

fn stage_and_commit(
    staging: &Path,
    job_dir: &Path,
    job_exists: bool,
    files: &[(&str, &[u8])],
    cleanup: &mut StageCleanup,
) -> BridgeResult<()> {
    #[cfg(test)]
    if let Some((last, _)) = files.last() {
        rollback_tests::before_writes(staging, last);
    }
    for (file, bytes) in files {
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        if lstat(job_dir)?.is_some() {
            return Err(io_msg(job_dir, "target appeared during publication"));
        }
        return std::fs::rename(staging, job_dir).map_err(|e| io_err(job_dir, e));
    }
    let backup = staging.join(".previous");
    std::fs::create_dir(&backup).map_err(|e| io_err(&backup, e))?;
    cleanup.previous = true;
    let mut done = Vec::with_capacity(files.len());
    let mut failure = None;
    for &(file, bytes) in files {
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let staged = staging.join(file);
        let mut install = || {
            require_real_ancestors(job_dir)?;
            require_real_ancestors(&backup)?;
            let old = lstat(&target)?;
            let had_previous = old.is_some();
            if let Some(meta) = old {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
                if lstat(&previous)?.is_some() {
                    return Err(io_msg(&previous, "backup path occupied"));
                }
                let tracked = TrackedFile {
                    id: foundation::file_id::FileId::from_path(&target)
                        .map_err(|e| io_err(&target, e))?,
                    meta,
                };
                std::fs::rename(&target, &previous).map_err(|e| io_err(&target, e))?;
                cleanup.files.insert(previous.clone(), tracked);
            }
            done.push((file, had_previous, None));
            #[cfg(test)]
            if done.len() == files.len() {
                rollback_tests::before_last_install(staging, &target);
            }
            require_real_ancestors(job_dir)?;
            if lstat(&target)?.is_some() {
                return Err(io_msg(&target, "target appeared during publication"));
            }
            require_real_ancestors(staging)?;
            cleanup.check_file(&staged)?;
            std::fs::rename(&staged, &target).map_err(|e| io_err(&target, e))?;
            cleanup.files.remove(&staged);
            done.last_mut().unwrap().2 = Some(bytes);
            Ok(())
        };
        if let Err(error) = install() {
            failure = Some(error);
            break;
        }
    }
    let Some(mut err) = failure else {
        return Ok(());
    };
    for (file, had_previous, installed) in done.into_iter().rev() {
        if !had_previous && installed.is_none() {
            continue;
        }
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let mut restore = || {
            require_real_ancestors(job_dir)?;
            let current = lstat(&target)?;
            if let Some(meta) = &current {
                let changed = || io_msg(&target, "target occupied or edited");
                let expected = installed.ok_or_else(changed)?;
                if !meta.is_file() || meta.len() != expected.len() as u64 {
                    return Err(changed());
                }
                use std::io::Read as _;
                let mut input = std::fs::File::open(&target).map_err(|e| io_err(&target, e))?;
                let mut buf = [0; 8192];
                for part in expected.chunks(buf.len()) {
                    input
                        .read_exact(&mut buf[..part.len()])
                        .map_err(|e| io_err(&target, e))?;
                    if &buf[..part.len()] != part {
                        return Err(changed());
                    }
                }
            }
            if had_previous {
                require_real_ancestors(&backup)?;
                cleanup.check_file(&previous)?;
                // A failed rename leaves the prior file recoverable. Never
                // delete an incumbent first to make a restore succeed.
                std::fs::rename(&previous, &target).map_err(|e| io_err(&target, e))?;
                cleanup.files.remove(&previous);
            } else if current.is_some() {
                std::fs::remove_file(&target).map_err(|e| io_err(&target, e))?;
            }
            Ok(())
        };
        if let Err(problem) = restore() {
            let detail = if had_previous {
                cleanup.retain = true;
                format!(
                    "restore failed: {problem}. Recovery backup: {}",
                    previous.display()
                )
            } else {
                format!("rollback failed: {problem}")
            };
            if let CrashTelemetryError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// ------------------------------------------------------------- entry point

/// Runs the crash, verifies bit-exact replay, writes the telemetry CSV, pulse plot PNG and
/// crash report JSON to `out_dir/<name>/` and publishes them into `db`.
///
/// Fails closed: the spec and `out_dir` are validated first, every metric is computed and
/// self-checked before anything is written, publishing is staged on a copy of `db`, the files
/// are written all-or-nothing without following symlinks, and `db` is only replaced once every
/// file is in place. On any error `db` and the job directory are left as they were.
pub fn run_crash_telemetry_bridge(
    spec: &CrashTelemetrySpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<CrashTelemetryReport, CrashTelemetryError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let out_dir = out_dir.as_path();
    // Refuse a symlinked or non-directory out_dir, or one below a symlinked ancestor,
    // before doing any work.
    let mut existing = Some(out_dir);
    while let Some(p) = existing {
        if p.as_os_str().is_empty() {
            break;
        }
        if lstat(p)?.is_some() {
            require_real_ancestors(p)?;
            break;
        }
        existing = p.parent();
    }

    let body = build_body(spec);
    let substeps = choose_substeps(spec, &body)?;

    // Two independent runs must agree bit for bit.
    let run_a = simulate(spec, substeps)?;
    let run_b = simulate(spec, substeps)?;
    let bit_exact = frames_bit_equal(&run_a.frames, &run_b.frames)
        && run_a.first_contact_s.map(f64::to_bits) == run_b.first_contact_s.map(f64::to_bits);
    if !bit_exact || run_a.final_hash() != run_b.final_hash() {
        return Err(CrashTelemetryError::ReplayMismatch {
            run_a: run_a.final_hash(),
            run_b: run_b.final_hash(),
        });
    }
    let replay = ReplayVerification {
        run_a_hash: run_a.final_hash(),
        run_b_hash: run_b.final_hash(),
        samples_compared: run_a.frames.len(),
        bit_exact,
    };
    if run_a.first_contact_s.is_none() {
        return Err(CrashTelemetryError::Simulation(
            "the vehicle never reached the barrier within the run".into(),
        ));
    }

    let ch = channels(&run_a.frames, spec.dt)?;
    let pulse = pulse_metrics(spec, &run_a, &ch)?;
    let dv_tol = DELTA_V_REL_TOL * pulse.measured_delta_v_mps.abs().max(spec.initial_speed_mps);
    if (pulse.delta_v_mps - pulse.measured_delta_v_mps).abs() > dv_tol {
        return Err(CrashTelemetryError::Metrics(format!(
            "pulse delta-v {:.4} m/s disagrees with the measured {:.4} m/s",
            pulse.delta_v_mps, pulse.measured_delta_v_mps
        )));
    }
    let injury = injury_metrics(spec, &ch)?;
    let energy = energy_balance(&run_a)?;
    let safety_passed = injury.hic15 <= HIC15_LIMIT
        && injury.asi <= ASI_LIMIT
        && injury.clip_3ms_g <= CLIP_3MS_LIMIT_G;

    let e0 = energy.initial_kinetic_j + run_a.frames.first().map_or(0.0, |f| f.elastic_j);
    let csv = telemetry_csv(&run_a, &ch, e0);
    let raw_g: Vec<f64> = ch.ax_raw.iter().map(|a| a / STANDARD_G).collect();
    let cfc_g: Vec<f64> = ch.ax60.iter().map(|a| a / STANDARD_G).collect();
    let rgba = render_pulse_plot(spec.dt, &raw_g, &cfc_g, (pulse.peak_time_s, -pulse.peak_g));
    let png = mediaio::export_rgba_png_bytes(PLOT_WIDTH, PLOT_HEIGHT, &rgba)
        .map_err(CrashTelemetryError::Render)?;

    let csv_sha = sha256_hex(csv.as_bytes());
    let png_sha = sha256_hex(&png);
    let report = report_json(&ReportInputs {
        spec,
        substeps,
        node_count: run_a.node_count,
        beam_count: run_a.beam_count,
        pulse: &pulse,
        injury: &injury,
        energy: &energy,
        replay: &replay,
        safety_passed,
        telemetry: (&csv_sha, csv.len()),
        plot: (&png_sha, png.len()),
    });

    let entries: [(&'static str, &'static str, AssetKind, &[u8]); 3] = [
        (
            "telemetry",
            TELEMETRY_FILE,
            AssetKind::Generic,
            csv.as_bytes(),
        ),
        ("pulse_plot", PLOT_FILE, AssetKind::Texture, &png),
        (
            "crash_report",
            REPORT_FILE,
            AssetKind::Generic,
            report.as_bytes(),
        ),
    ];

    let job_dir = out_dir.join(&spec.name);
    let prefix = bridge_uri_prefix(&spec.name);
    let replay_hex = format!("{:016x}", replay.run_a_hash);

    // Publish into a staged copy of `db`: any failure leaves the caller's database untouched.
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for &(role, file, kind, bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            (
                "format".to_string(),
                file.rsplit('.').next().unwrap_or("").to_string(),
            ),
            ("bridge".to_string(), spec.name.clone()),
            ("role".to_string(), role.to_string()),
            ("sha256".to_string(), sha256.clone()),
            ("replay_hash".to_string(), replay_hex.clone()),
            ("source".to_string(), "crash_sim_core".to_string()),
            ("tool".to_string(), BRIDGE_TOOL_NAME.to_string()),
            ("tool_version".to_string(), BRIDGE_TOOL_VERSION.to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), kind, bytes.to_vec(), metadata);
        artifacts.push(CrashArtifact {
            role,
            file,
            uri,
            path: job_dir.join(file),
            asset_id,
            kind,
            sha256,
            byte_len: bytes.len(),
        });
    }
    let id = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| CrashTelemetryError::AssetDb(format!("{role} not published")))
    };
    let (telemetry_id, plot_id, report_id) =
        (id("telemetry")?, id("pulse_plot")?, id("crash_report")?);
    for (dependent, depends_on) in [
        (plot_id, telemetry_id),
        (report_id, telemetry_id),
        (report_id, plot_id),
    ] {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| CrashTelemetryError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(CrashTelemetryError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    let files: Vec<(&str, &[u8])> = entries.iter().map(|&(_, f, _, b)| (f, b)).collect();
    write_artifacts_atomically(out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(CrashTelemetryReport {
        name: spec.name.clone(),
        job_dir,
        substeps,
        node_count: run_a.node_count,
        beam_count: run_a.beam_count,
        sample_count: run_a.frames.len(),
        duration_s: spec.duration_s(),
        pulse,
        injury,
        energy,
        replay,
        safety_passed,
        artifacts,
        telemetry_csv: csv,
        report_json: report,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_validation_rejects_paths_and_reserved_names() {
        for bad in [
            "", "..", "a/b", "a\\b", "x.y", "-lead", "CON", "com1", "a b", "é",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?} accepted");
        }
        for good in ["frontal_15", "Run-2", "a"] {
            assert!(validate_name(good).is_ok(), "{good:?} refused");
        }
        assert!(validate_name(&"x".repeat(MAX_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn body_is_a_closed_lattice_ahead_of_the_barrier() {
        let spec = CrashTelemetrySpec::frontal("unit");
        let body = build_body(&spec);
        assert_eq!(body.nodes.len(), SECTIONS * NODES_PER_SECTION);
        // 3 rings x 6 + 2 bays x 12.
        assert_eq!(body.beams.len(), 3 * 6 + 2 * 12);
        let mass: f64 = body.nodes.iter().map(|n| n.mass).sum();
        assert!((mass - spec.vehicle_mass_kg).abs() < 1e-9 * spec.vehicle_mass_kg);
        let plane = &body.planes[0];
        for n in &body.nodes {
            let d = (n.pos - plane.point).dot(plane.normal);
            assert!(d >= spec.barrier_gap_m - 1e-12, "node {} at {d}", n.id);
        }
    }

    #[test]
    fn crush_capacity_is_enforced() {
        let mut spec = CrashTelemetrySpec::frontal("cap");
        spec.initial_speed_mps = 30.0;
        assert!(
            matches!(spec.validate(), Err(CrashTelemetryError::InvalidSpec(m)) if m.contains("crush zone"))
        );
    }

    #[test]
    fn plot_line_reaches_both_ends() {
        let mut hits = Vec::new();
        draw_line(0, 0, 5, -3, &mut |x, y, _| hits.push((x, y)), [0; 4]);
        assert_eq!(hits.first(), Some(&(0, 0)));
        assert_eq!(hits.last(), Some(&(5, -3)));
    }
}

#[cfg(test)]
mod rollback_tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Change {
        StagedWrite,
        Directory,
        File,
        EditedTelemetry,
        Missing,
        ForeignCleanup,
        #[cfg(unix)]
        DenyRestore,
        #[cfg(unix)]
        DenyCleanup,
    }
    thread_local! {
        static CHANGE: Cell<Option<Change>> = const { Cell::new(None) };
    }

    // Change real filesystem entries between the last backup and its install.
    // Every write, failure, undo and cleanup still goes through the bridge.

    pub(super) fn before_writes(stage: &Path, last: &str) {
        if CHANGE.get() == Some(Change::StagedWrite) {
            CHANGE.take();
            fs::write(stage.join(last), "independent").unwrap();
        }
    }

    #[test]
    fn occupied_final_staged_write_preserves_all_outputs_and_the_foreign_file() {
        check(Change::StagedWrite);
    }

    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        let Some(change) = CHANGE.take() else { return };
        let job = target.parent().unwrap();
        match change {
            Change::StagedWrite => unreachable!(),
            Change::Directory => {
                fs::create_dir(target).unwrap();
                fs::write(target.join("mine"), "foreign").unwrap();
            }
            Change::File => fs::write(target, "foreign").unwrap(),
            Change::EditedTelemetry | Change::Missing => {
                if change == Change::EditedTelemetry {
                    fs::write(job.join(TELEMETRY_FILE), "foreign").unwrap();
                }
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            }
            Change::ForeignCleanup => fs::write(stage.join(".previous/other"), "personal").unwrap(),
            #[cfg(unix)]
            Change::DenyRestore | Change::DenyCleanup => {
                use std::os::unix::fs::PermissionsExt;
                let path = if change == Change::DenyRestore {
                    job
                } else {
                    stage.parent().unwrap()
                };
                fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
            }
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn check(change: Change) {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "crash-telemetry",
        ));
        let mut spec = CrashTelemetrySpec::frontal("repeat");
        let mut db = AssetDb::new();
        let first = run_crash_telemetry_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.job_dir;
        fs::write(job.join("notes"), "keep").unwrap();
        #[cfg(unix)]
        let permissions = [&root.0, job].map(|p| (p, p.metadata().unwrap().permissions()));
        spec.initial_speed_mps = 14.0;
        CHANGE.set(Some(change));
        let result = run_crash_telemetry_bridge(&spec, &root.0, &mut db);
        #[cfg(unix)]
        for (path, mode) in permissions {
            fs::set_permissions(path, mode).unwrap();
        }
        assert!(CHANGE.take().is_none(), "did not reach the last install");
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"keep");

        let stage = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path())
            .find(|path| path != job);
        let mut retained = Vec::new();
        let published = match change {
            Change::ForeignCleanup => {
                let other = stage
                    .as_ref()
                    .expect("foreign entry deleted")
                    .join(".previous/other");
                assert_eq!(fs::read(&other).unwrap(), b"personal");
                retained.push((other, b"personal".to_vec()));
                true
            }
            #[cfg(unix)]
            Change::DenyCleanup => {
                assert!(stage.is_some(), "cleanup should be denied");
                true
            }
            _ => false,
        };
        if published {
            let report = result.unwrap();
            assert_ne!(report.telemetry_csv, first.telemetry_csv);
            for art in &report.artifacts {
                assert!(
                    fs::read(&art.path).unwrap().as_slice()
                        == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
                );
            }
        } else {
            let error = result.expect_err("overwrote a late occupant");
            assert!(matches!(error, CrashTelemetryError::Io { .. }));
            assert!(db.records().eq(old.records()));
            let message = error.to_string();
            if change == Change::StagedWrite {
                let last = first.artifact("crash_report").unwrap();
                let other = stage
                    .as_ref()
                    .expect("lost a file we did not create")
                    .join(last.file);
                assert_eq!(fs::read(&other).unwrap(), b"independent");
                assert!(message.contains(&other.display().to_string()), "{message}");
                retained.push((other, b"independent".to_vec()));
            }
            for art in &first.artifacts {
                let original = old.get_by_uri(&art.uri).unwrap().payload.as_slice();
                let occupied = match change {
                    Change::Directory | Change::File => art.role == "crash_report",
                    Change::EditedTelemetry => art.role == "telemetry",
                    _ => false,
                };
                if occupied {
                    let other = if art.path.is_dir() {
                        art.path.join("mine")
                    } else {
                        art.path.clone()
                    };
                    assert!(
                        fs::read(&other).unwrap() == b"foreign",
                        "lost a late occupant"
                    );
                    fs::rename(&art.path, job.join("moved")).unwrap();
                }
                #[cfg(unix)]
                let denied = change == Change::DenyRestore;
                #[cfg(not(unix))]
                let denied = false;
                if denied || occupied {
                    let backup = stage
                        .as_ref()
                        .expect("lost a previous file")
                        .join(".previous")
                        .join(art.file);
                    assert!(fs::read(&backup).unwrap() == original);
                    assert!(message.contains(&backup.display().to_string()), "{message}");
                    retained.push((backup, original.to_vec()));
                } else {
                    assert!(fs::read(&art.path).unwrap() == original, "{}", art.file);
                }
            }
            if change == Change::Missing {
                assert!(stage.is_none());
            }
        }
        let retry = run_crash_telemetry_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(retry.telemetry_csv, first.telemetry_csv);
        for art in &retry.artifacts {
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
        for (path, bytes) in retained {
            assert!(fs::read(path).unwrap() == bytes);
        }
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"keep");
    }

    #[test]
    fn blocked_restore_retains_the_backup() {
        check(Change::Directory);
    }
    #[test]
    fn a_late_regular_file_is_preserved() {
        check(Change::File);
    }
    #[test]
    fn changed_telemetry_survives_rollback() {
        check(Change::EditedTelemetry);
    }
    #[test]
    fn missing_last_member_restores_all_files() {
        check(Change::Missing);
    }
    #[test]
    fn cleanup_leaves_independent_files_unmodified() {
        check(Change::ForeignCleanup);
    }
    #[cfg(unix)]
    #[test]
    fn permission_denied_on_install_and_all_restores() {
        check(Change::DenyRestore);
    }
    #[cfg(unix)]
    #[test]
    fn cleanup_denied_after_publication_adopts_assets_and_reports_stage() {
        const CHILD: &str = "FORGE_TEST_CRASH_TELEMETRY_CLEANUP";
        if std::env::var_os(CHILD).is_some() {
            check(Change::DenyCleanup);
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_telemetry_bridge::rollback_tests::cleanup_denied_after_publication_adopts_assets_and_reports_stage", "--nocapture"])
            .env(CHILD, "1")
            .output().unwrap();
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success(), "{stderr}");
        assert!(
            stderr.contains("cleanup") && stderr.contains(".repeat.staging-"),
            "{stderr}"
        );
    }
}
