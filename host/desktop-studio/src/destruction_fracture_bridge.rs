//! Destruction fracture <-> rigid-body / render / AssetDb bridge.
//!
//! Turns a [`DestructionFractureSpec`] (a box slab hit by a point-mass
//! impactor) into a checksummed fracture package:
//!
//! 1. Validates the whole spec and the output path fail-closed (finite
//!    floats, dimension / count / range limits, portable names, no `..`).
//! 2. Resolves the impact with [`destruction::impact_impulse::resolve`]
//!    (restitution + Coulomb friction) and applies the impulse to the slab
//!    spawned in a [`destruction::handoff::RigidWorldState`].
//! 3. Runs the Griffith / LEFM check
//!    ([`destruction::griffith_fracture::stress_intensity`] against `K_IC`):
//!    the contact stress is `normal_impulse / (contact_duration * contact_area)`.
//!    A sub-critical load leaves the slab as one intact chunk.
//! 4. Places Voronoi seeds on the slab mid-plane around the impact point with
//!    Weibull-distributed radii from
//!    [`destruction::fragment_distribution::FragmentSampler`], fractures the
//!    slab with [`destruction::voronoi::fracture_box_voronoi`], and replaces
//!    the parent body with the chunks via
//!    [`destruction::handoff::handoff_fracture_transactional`] (mass, volume,
//!    first moment, inertia and momentum preserved).
//! 5. Welds face-adjacent chunks with [`destruction::joints::add_weld_joint`],
//!    loads each weld with the impact force attenuated by distance, breaks
//!    over-threshold welds with [`destruction::joints::evaluate_joint_failures`]
//!    and extracts debris islands with
//!    [`destruction::joints::connected_components`].
//! 6. Feeds every chunk into a deterministic [`rigid_body::step::World`]
//!    (`BuiltinPgs`) as a dynamic convex hull over a ground plane; intact welds
//!    become three zero-length distance joints on the shared face. The
//!    simulation tracks kinetic / mechanical energy, debris settling and
//!    bounding extents per step.
//! 7. Renders a deterministic two-panel preview PNG (front view of the
//!    fractured slab with the impact point, top view of the settled debris).
//! 8. Emits a deterministic fracture report JSON and a SHA-256 manifest.
//!
//! Artifacts are written all-or-nothing to `<out_dir>/<name>/` without
//! following symlinks and registered in [`AssetDb`] under
//! `physics://destruction_fracture/<name>/...` (report and manifest as
//! [`AssetKind::Generic`], the preview as [`AssetKind::Texture`]) with
//! dependency edges `preview -> report` and `manifest -> {report, preview}`.
//! The database is only updated once every file is in place.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use destruction::config::DestructionConfig;
use destruction::fragment_distribution::{FragmentSampler, SizeDistribution, SplitMix64};
use destruction::griffith_fracture::{
    CrackGeometry, critical_crack_length, energy_release_rate, stress_intensity,
};
use destruction::handoff::{RigidWorldState, handoff_fracture_transactional};
use destruction::impact_impulse::{self, Contact as ImpactContact};
use destruction::joints::{add_weld_joint, connected_components, evaluate_joint_failures};
use destruction::voronoi::{ConvexCell, Vec3 as DVec3, fracture_box_voronoi};
use rigid_body::body::{BodyDesc, BodyId, Shape};
use rigid_body::joints::JointKind;
use rigid_body::rapier_backend::RigidBackend;
use rigid_body::settings::Rigid31Settings;
use rigid_body::step::World as RigidWorld;
use rigid_body::{Quat as RbQuat, Vec3 as RbVec3};

// ---------------------------------------------------------------- limits

/// Minimum slab half extent on every axis (metres).
pub const MIN_HALF_EXTENT: f64 = 0.05;
/// Maximum slab half extent on every axis (metres).
pub const MAX_HALF_EXTENT: f64 = 10.0;
/// Maximum gap between the slab base and the ground plane (metres).
pub const MAX_GROUND_CLEARANCE: f64 = 1.0;
/// Slab density range (kg/m^3).
pub const MIN_DENSITY: f64 = 100.0;
/// Slab density range (kg/m^3).
pub const MAX_DENSITY: f64 = 50_000.0;
/// Minimum Voronoi fragment count for a fracturing impact.
pub const MIN_FRAGMENTS: usize = 2;
/// Maximum Voronoi fragment count.
pub const MAX_FRAGMENTS: usize = 48;
/// Maximum rigid-body steps.
pub const MAX_STEPS: u32 = 2000;
/// Rigid-body time step range (seconds).
pub const MIN_DT: f64 = 1.0e-4;
/// Rigid-body time step range (seconds).
pub const MAX_DT: f64 = 0.05;
/// Preview size limits (pixels).
pub const MIN_PREVIEW: u32 = 64;
/// Preview size limits (pixels).
pub const MAX_PREVIEW: u32 = 2048;
/// Maximum name length (bytes).
pub const MAX_NAME_LEN: usize = 64;
/// Relative tolerance on chunk mass / volume conservation.
pub const CONSERVATION_TOLERANCE: f64 = 1.0e-9;
/// Relative tolerance on linear momentum conservation across impact and handoff.
pub const MOMENTUM_TOLERANCE: f64 = 1.0e-9;
/// Gravity magnitude used by the debris simulation (m/s^2).
pub const GRAVITY: f64 = 9.81;
/// Margin (pixels) around each preview panel's content.
pub const PREVIEW_MARGIN: u32 = 8;
/// Preview background colour.
pub const PREVIEW_BACKGROUND: [u8; 3] = [22, 24, 30];
/// Preview panel separator colour.
pub const PREVIEW_SEPARATOR: [u8; 3] = [90, 92, 100];
/// Impact marker colour.
pub const IMPACT_MARKER: [u8; 3] = [255, 255, 255];

pub const REPORT_SCHEMA: &str = "forge.destruction_fracture.report.v1";
pub const MANIFEST_SCHEMA: &str = "forge.destruction_fracture.manifest.v1";
pub const URI_PREFIX: &str = "physics://destruction_fracture";
/// Artifact roles in publication order.
pub const ROLES: [&str; 3] = ["report", "preview", "manifest"];

const WINDOWS_RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

const DESTRUCTION_TOML: &str = "\
destruct34_max_config_bytes = 65536
destruct34_max_seeds = 64
destruct34_max_vertices = 65536
destruct34_max_joints = 4096
destruct34_reference_error = \"1e-9\"
destruct34_momentum_error = \"1e-9\"
destruct34_step_seconds = \"0.008333333333333333\"
destruct34_settle_steps = 2400
destruct34_observe_steps = 240
destruct34_max_speed = \"0.01\"
destruct34_max_angular_speed = \"0.01\"
destruct34_max_penetration = \"0.001\"
destruct34_max_drift = \"0.001\"
destruct34_coord_abs_max = \"10000.0\"
destruct34_density = \"2400.0\"
destruct34_gravity = \"9.81\"
destruct34_restitution = \"0.15\"
destruct34_friction = \"0.55\"
destruct34_run_id = \"iw8-destruction-fracture\"
destruct34_artifact_subdir = \"destruction-fracture\"
";

const RIGID_TOML: &str = "\
rigid31_box_count = 1000
rigid31_step_seconds = \"0.008333333333333333\"
rigid31_settle_steps = 2400
rigid31_observe_steps = 4800
rigid31_max_penetration_edges = \"0.01\"
rigid31_max_centre_drift_edges = \"0.05\"
rigid31_max_linear_speed = \"0.01\"
rigid31_max_angular_speed = \"0.01\"
rigid31_numeric_relative_tolerance = \"1e-10\"
rigid31_numeric_absolute_tolerance = \"1e-12\"
rigid31_fixture_dir = \"tests/fixtures\"
rigid31_artifact_subdir = \"node31-acceptance\"
rigid31_max_root_search_levels = 12
rigid31_max_bodies = 4096
rigid31_max_pairs = 65536
rigid31_max_joints = 2048
rigid31_max_steps = 20000
rigid31_max_input_bytes = 4194304
rigid31_max_output_bytes = 2147483648
rigid31_max_gjk_iterations = 64
rigid31_max_epa_iterations = 64
rigid31_max_epa_faces = 512
rigid31_solver_velocity_iterations = 24
rigid31_solver_position_iterations = 8
rigid31_probe_timeout_seconds = 60
rigid31_mass_min = \"1e-6\"
rigid31_mass_max = \"1e9\"
rigid31_inertia_min = \"1e-15\"
rigid31_inertia_max = \"1e18\"
rigid31_extent_min = \"1e-4\"
rigid31_extent_max = \"1e4\"
rigid31_coord_abs_max = \"1e6\"
rigid31_vel_abs_max = \"1e4\"
rigid31_ang_vel_abs_max = \"1e4\"
rigid31_dt_min = \"1e-6\"
rigid31_dt_max = \"0.1\"
rigid31_gravity_abs_max = \"1e3\"
rigid31_restitution_min = \"0.0\"
rigid31_restitution_max = \"1.0\"
rigid31_friction_min = \"0.0\"
rigid31_friction_max = \"10.0\"
";

// ------------------------------------------------------------------ errors

/// Failure of a bridge run. Nothing is written or registered on error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestructionFractureError {
    /// The spec or the output path failed validation.
    InvalidSpec(String),
    /// Impact resolution, Griffith check, Voronoi fracture, handoff or weld failure.
    Fracture(String),
    /// A conservation invariant (mass, volume, momentum) was violated.
    Conservation(String),
    /// Rigid-body world setup or stepping failed.
    Simulation(String),
    /// Preview rendering or PNG encoding failed.
    Render(String),
    /// File system failure (including refused symlinks).
    Io { path: String, message: String },
    /// Asset database publication failed.
    AssetDb(String),
}

impl fmt::Display for DestructionFractureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid fracture spec: {m}"),
            Self::Fracture(m) => write!(f, "fracture failed: {m}"),
            Self::Conservation(m) => write!(f, "conservation check failed: {m}"),
            Self::Simulation(m) => write!(f, "debris simulation failed: {m}"),
            Self::Render(m) => write!(f, "preview render failed: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "asset database publish failed: {m}"),
        }
    }
}

impl std::error::Error for DestructionFractureError {}

type FractureResult<T> = Result<T, DestructionFractureError>;

fn invalid(msg: impl Into<String>) -> DestructionFractureError {
    DestructionFractureError::InvalidSpec(msg.into())
}

fn fracture_err(stage: &str, e: impl fmt::Display) -> DestructionFractureError {
    DestructionFractureError::Fracture(format!("{stage}: {e}"))
}

fn sim_err(stage: &str, e: impl fmt::Display) -> DestructionFractureError {
    DestructionFractureError::Simulation(format!("{stage}: {e}"))
}

// -------------------------------------------------------------------- spec

/// A box slab resting above a ground plane, struck on its `+z` face by a
/// point-mass impactor travelling along `-z`.
#[derive(Debug, Clone, PartialEq)]
pub struct DestructionFractureSpec {
    /// Job name: artifact directory, file prefix and AssetDb URI segment.
    pub name: String,
    /// Slab half extents `[x, y, z]` (metres). The slab is centred on `x = z = 0`.
    pub half_extents: [f64; 3],
    /// Gap between the slab base and the ground plane `y = 0` (metres).
    pub ground_clearance: f64,
    /// Slab density (kg/m^3).
    pub density: f64,
    /// Voronoi fragment count when the impact is super-critical.
    pub fragment_count: usize,
    /// Seed for the fragment distribution RNG.
    pub seed: u64,
    /// Weibull scale of the seed radius around the impact, as a fraction of
    /// the smaller in-plane half extent.
    pub fragment_scale: f64,
    /// Weibull shape of the seed radius distribution.
    pub fragment_shape: f64,
    /// Impact point on the `+z` face as fractions of the `x` / `y` half extents.
    pub impact_uv: [f64; 2],
    /// Impactor mass (kg).
    pub impactor_mass: f64,
    /// Impactor speed along `-z` (m/s).
    pub impactor_speed: f64,
    /// Restitution of the impact and of debris contacts.
    pub restitution: f64,
    /// Coulomb friction of the impact and of debris contacts.
    pub friction: f64,
    /// Impact contact duration (s), converting the impulse into a force.
    pub contact_duration: f64,
    /// Impact contact area (m^2), converting the force into a stress.
    pub contact_area: f64,
    /// Mode-I fracture toughness `K_IC` (Pa * sqrt(m)).
    pub fracture_toughness: f64,
    /// Initial flaw half length `a` (m).
    pub crack_half_length: f64,
    /// Griffith geometry factor `Y`.
    pub geometry_factor: f64,
    /// Young's modulus (Pa) for the energy release rate.
    pub youngs_modulus: f64,
    /// Weld break force (N).
    pub weld_force_threshold: f64,
    /// Weld break torque (N*m).
    pub weld_torque_threshold: f64,
    /// Decay length (m) of the impact force transmitted to welds.
    pub load_decay_length: f64,
    /// Rigid-body steps.
    pub steps: u32,
    /// Rigid-body time step (s).
    pub dt: f64,
    /// Linear speed (m/s) below which a chunk counts as at rest.
    pub settle_speed: f64,
    /// Angular speed (rad/s) below which a chunk counts as at rest.
    pub settle_angular_speed: f64,
    /// Preview PNG width (pixels, even: two panels side by side).
    pub preview_width: u32,
    /// Preview PNG height (pixels).
    pub preview_height: u32,
}

impl DestructionFractureSpec {
    /// A concrete wall panel (1.2 m x 1.0 m x 0.2 m) hit by a 20 kg impactor at 30 m/s.
    pub fn demo(name: &str) -> Self {
        Self {
            name: name.to_string(),
            half_extents: [0.6, 0.5, 0.1],
            ground_clearance: 0.002,
            density: 2400.0,
            fragment_count: 8,
            seed: 0x1D8A_F00D,
            fragment_scale: 0.55,
            fragment_shape: 1.6,
            impact_uv: [0.15, 0.1],
            impactor_mass: 20.0,
            impactor_speed: 30.0,
            restitution: 0.2,
            friction: 0.5,
            contact_duration: 0.002,
            contact_area: 0.01,
            fracture_toughness: 1.0e6,
            crack_half_length: 0.005,
            geometry_factor: 1.12,
            youngs_modulus: 30.0e9,
            weld_force_threshold: 60_000.0,
            weld_torque_threshold: 20_000.0,
            load_decay_length: 0.25,
            steps: 360,
            dt: 1.0 / 120.0,
            settle_speed: 0.05,
            settle_angular_speed: 0.1,
            preview_width: 512,
            preview_height: 256,
        }
    }

    /// Slab bounds `(min, max)` in world space.
    pub fn slab_bounds(&self) -> ([f64; 3], [f64; 3]) {
        let [hx, hy, hz] = self.half_extents;
        let base = self.ground_clearance;
        ([-hx, base, -hz], [hx, base + 2.0 * hy, hz])
    }

    /// World-space impact point on the `+z` face.
    pub fn impact_point(&self) -> [f64; 3] {
        let [hx, hy, hz] = self.half_extents;
        [
            self.impact_uv[0] * hx,
            self.ground_clearance + hy + self.impact_uv[1] * hy,
            hz,
        ]
    }

    /// Validates every field fail-closed.
    pub fn validate(&self) -> FractureResult<()> {
        validate_name(&self.name)?;
        for (axis, &h) in ["x", "y", "z"].iter().zip(&self.half_extents) {
            in_range(
                &format!("half_extents.{axis}"),
                h,
                MIN_HALF_EXTENT,
                MAX_HALF_EXTENT,
            )?;
        }
        in_range(
            "ground_clearance",
            self.ground_clearance,
            0.0,
            MAX_GROUND_CLEARANCE,
        )?;
        in_range("density", self.density, MIN_DENSITY, MAX_DENSITY)?;
        if !(MIN_FRAGMENTS..=MAX_FRAGMENTS).contains(&self.fragment_count) {
            return Err(invalid(format!(
                "fragment_count {} outside {MIN_FRAGMENTS}..={MAX_FRAGMENTS}",
                self.fragment_count
            )));
        }
        in_range("fragment_scale", self.fragment_scale, 0.05, 4.0)?;
        in_range("fragment_shape", self.fragment_shape, 0.5, 8.0)?;
        in_range("impact_uv.u", self.impact_uv[0], -0.9, 0.9)?;
        in_range("impact_uv.v", self.impact_uv[1], -0.9, 0.9)?;
        in_range("impactor_mass", self.impactor_mass, 1.0e-3, 1.0e5)?;
        in_range("impactor_speed", self.impactor_speed, 0.01, 2000.0)?;
        in_range("restitution", self.restitution, 0.0, 1.0)?;
        in_range("friction", self.friction, 0.0, 2.0)?;
        in_range("contact_duration", self.contact_duration, 1.0e-5, 1.0)?;
        in_range("contact_area", self.contact_area, 1.0e-6, 10.0)?;
        in_range("fracture_toughness", self.fracture_toughness, 1.0e3, 1.0e9)?;
        in_range("crack_half_length", self.crack_half_length, 1.0e-6, 0.5)?;
        in_range("geometry_factor", self.geometry_factor, 0.1, 5.0)?;
        in_range("youngs_modulus", self.youngs_modulus, 1.0e6, 1.0e13)?;
        in_range(
            "weld_force_threshold",
            self.weld_force_threshold,
            1.0,
            1.0e12,
        )?;
        in_range(
            "weld_torque_threshold",
            self.weld_torque_threshold,
            1.0e-3,
            1.0e12,
        )?;
        in_range("load_decay_length", self.load_decay_length, 1.0e-3, 100.0)?;
        if self.steps == 0 || self.steps > MAX_STEPS {
            return Err(invalid(format!(
                "steps {} outside 1..={MAX_STEPS}",
                self.steps
            )));
        }
        in_range("dt", self.dt, MIN_DT, MAX_DT)?;
        in_range("settle_speed", self.settle_speed, 1.0e-4, 10.0)?;
        in_range(
            "settle_angular_speed",
            self.settle_angular_speed,
            1.0e-4,
            10.0,
        )?;
        for (what, v) in [
            ("preview_width", self.preview_width),
            ("preview_height", self.preview_height),
        ] {
            if !(MIN_PREVIEW..=MAX_PREVIEW).contains(&v) {
                return Err(invalid(format!(
                    "{what} {v} outside {MIN_PREVIEW}..={MAX_PREVIEW}"
                )));
            }
        }
        if !self.preview_width.is_multiple_of(2) {
            return Err(invalid("preview_width must be even (two panels)"));
        }
        let [hx, hy, hz] = self.half_extents;
        let mass = 8.0 * hx * hy * hz * self.density;
        if !(mass.is_finite() && mass <= 1.0e8) {
            return Err(invalid(format!("slab mass {mass} kg exceeds 1e8 kg")));
        }
        // Smallest chunk must stay well above the rigid-body mass floor.
        if mass / (self.fragment_count as f64) < 1.0e-3 {
            return Err(invalid("slab too light for the requested fragment count"));
        }
        Ok(())
    }
}

// --------------------------------------------------------------- validation

/// AssetDb URI prefix for a job name.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

/// Rejects empty, over-long, path-like, reserved or non-portable names.
pub fn validate_name(name: &str) -> FractureResult<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(invalid(format!("name must be 1..={MAX_NAME_LEN} bytes")));
    }
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err(invalid(format!("name {name:?} must not contain a path")));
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
    if WINDOWS_RESERVED.contains(&name.to_ascii_lowercase().as_str()) {
        return Err(invalid(format!("name {name:?} is a reserved device name")));
    }
    Ok(())
}

fn in_range(what: &str, v: f64, lo: f64, hi: f64) -> FractureResult<()> {
    if !v.is_finite() {
        return Err(invalid(format!("{what} must be finite (got {v})")));
    }
    if !(lo..=hi).contains(&v) {
        return Err(invalid(format!("{what} {v} outside {lo}..={hi}")));
    }
    Ok(())
}

/// Rejects output paths with `..` components, control characters or
/// non-UTF-8 bytes, and strips trailing `/` and `/.` so the symlink guard
/// sees the directory itself.
pub fn validate_out_dir(out_dir: &Path) -> FractureResult<PathBuf> {
    let Some(text) = out_dir.to_str() else {
        return Err(invalid("output directory must be valid UTF-8"));
    };
    if text.chars().any(char::is_control) {
        return Err(invalid("output directory contains control characters"));
    }
    if out_dir
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(invalid(format!(
            "output directory {text:?} must not contain '..'"
        )));
    }
    normalize_path(out_dir)
}

// ------------------------------------------------------------------ report

/// Griffith / LEFM outcome of the impact.
#[derive(Debug, Clone, PartialEq)]
pub struct GriffithSummary {
    /// Contact stress `normal_impulse / (duration * area)` (Pa).
    pub applied_stress: f64,
    /// `K = Y * sigma * sqrt(pi * a)` (Pa * sqrt(m)).
    pub stress_intensity: f64,
    /// `K_IC` (Pa * sqrt(m)).
    pub fracture_toughness: f64,
    /// `G = K^2 / E` (J/m^2).
    pub energy_release_rate: f64,
    /// Crack half length at which `K` reaches `K_IC` under the applied stress (m).
    pub critical_crack_length: f64,
    /// `K >= K_IC`.
    pub fractured: bool,
}

/// Impact impulse outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct ImpactSummary {
    pub contact_point: [f64; 3],
    pub normal_impulse: f64,
    pub tangent_impulse: [f64; 3],
    /// Mean contact force `normal_impulse / contact_duration` (N).
    pub contact_force: f64,
    pub impactor_velocity_after: [f64; 3],
    pub slab_velocity: [f64; 3],
    pub slab_angular_velocity: [f64; 3],
    /// `|p_before - p_after|` across the impact (kg*m/s).
    pub linear_momentum_error: f64,
}

/// Seed placement statistics.
#[derive(Debug, Clone, PartialEq)]
pub struct FragmentStats {
    pub weibull_scale: f64,
    pub weibull_shape: f64,
    pub distribution_mean: f64,
    pub mean_seed_radius: f64,
    pub rejected_draws: u32,
    pub seeds: Vec<[f64; 3]>,
}

/// One fractured chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct FractureChunk {
    pub index: usize,
    /// Body id in the destruction hand-off world.
    pub body_id: u64,
    pub seed_id: u32,
    pub mass: f64,
    pub volume: f64,
    pub vertex_count: usize,
    pub initial_com: [f64; 3],
    pub initial_velocity: [f64; 3],
    pub final_position: [f64; 3],
    pub final_speed: f64,
    pub final_angular_speed: f64,
    /// Debris island index (after weld failures).
    pub island: usize,
}

/// A weld between two face-adjacent chunks.
#[derive(Debug, Clone, PartialEq)]
pub struct WeldBond {
    pub joint_id: u64,
    pub chunk_a: usize,
    pub chunk_b: usize,
    pub face_centroid: [f64; 3],
    pub load_force: f64,
    pub load_torque: f64,
    pub broken: bool,
}

/// A connected debris island over intact welds.
#[derive(Debug, Clone, PartialEq)]
pub struct DebrisIsland {
    pub chunks: Vec<usize>,
    pub mass: f64,
    pub com: [f64; 3],
}

/// Per-step debris telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct DebrisStep {
    pub step: u32,
    pub kinetic_energy: f64,
    /// Kinetic + gravitational potential energy (ground plane datum).
    pub mechanical_energy: f64,
    /// Largest net chunk displacement over the trailing
    /// [`SETTLE_WINDOW_SECONDS`] window divided by its duration (hand-off
    /// speed at step 0).
    pub max_speed: f64,
    /// Largest net chunk rotation angle over the same window divided by its
    /// duration (hand-off angular speed at step 0).
    pub max_angular_speed: f64,
    pub aabb_min: [f64; 3],
    pub aabb_max: [f64; 3],
}

/// One published artifact.
#[derive(Debug, Clone, PartialEq)]
pub struct FractureArtifact {
    pub role: &'static str,
    pub file: String,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Result of a successful bridge run.
#[derive(Debug, Clone, PartialEq)]
pub struct DestructionFractureReport {
    pub name: String,
    pub out_dir: PathBuf,
    pub griffith: GriffithSummary,
    pub impact: ImpactSummary,
    pub fragments: FragmentStats,
    pub parent_mass: f64,
    pub parent_volume: f64,
    pub chunks: Vec<FractureChunk>,
    pub welds: Vec<WeldBond>,
    pub islands: Vec<DebrisIsland>,
    /// `|sum(chunk mass) - parent mass| / parent mass`.
    pub mass_error: f64,
    /// `|sum(chunk volume) - parent volume| / parent volume`.
    pub volume_error: f64,
    /// Linear momentum change across the hand-off (kg*m/s).
    pub handoff_momentum_error: f64,
    /// Zero-length distance joints standing in for intact welds.
    pub rigid_joint_count: usize,
    pub steps: Vec<DebrisStep>,
    pub initial_kinetic_energy: f64,
    pub initial_mechanical_energy: f64,
    pub max_kinetic_energy: f64,
    pub final_kinetic_energy: f64,
    pub max_mechanical_energy: f64,
    /// First step from which every chunk stays below the settle speeds.
    pub settle_step: Option<u32>,
    pub initial_aabb: ([f64; 3], [f64; 3]),
    pub final_aabb: ([f64; 3], [f64; 3]),
    /// Union of every step's debris bounds.
    pub swept_aabb: ([f64; 3], [f64; 3]),
    pub preview_size: (u32, u32),
    pub report_json: String,
    pub manifest_json: String,
    pub artifacts: Vec<FractureArtifact>,
}

impl DestructionFractureReport {
    pub fn artifact(&self, role: &str) -> Option<&FractureArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }

    pub fn settled(&self) -> bool {
        self.settle_step.is_some()
    }
}

// ---------------------------------------------------------------- helpers

fn arr(v: DVec3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

fn dv(a: [f64; 3]) -> DVec3 {
    DVec3::new(a[0], a[1], a[2])
}

fn rb(v: DVec3) -> RbVec3 {
    RbVec3::from(v)
}

fn rb_arr(v: RbVec3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

fn destruction_config() -> FractureResult<DestructionConfig> {
    DestructionConfig::from_bytes(DESTRUCTION_TOML.as_bytes())
        .map_err(|e| fracture_err("destruction config", e))
}

// ---------------------------------------------------------------- impact

struct ImpactOutcome {
    summary: ImpactSummary,
    griffith: GriffithSummary,
}

fn resolve_impact(
    spec: &DestructionFractureSpec,
    world: &mut RigidWorldState,
    parent_id: u64,
) -> FractureResult<ImpactOutcome> {
    let parent = world
        .bodies
        .get(&parent_id)
        .ok_or_else(|| fracture_err("impact", "slab body missing"))?
        .clone();
    let [ixx, iyy, izz, ..] = parent.inertia_sym;
    let slab = impact_impulse::Body {
        inv_mass: 1.0 / parent.mass,
        inv_inertia: [
            [1.0 / ixx, 0.0, 0.0],
            [0.0, 1.0 / iyy, 0.0],
            [0.0, 0.0, 1.0 / izz],
        ],
        velocity: arr(parent.vel),
        angular_velocity: arr(parent.ang_vel),
    };
    let impactor = impact_impulse::Body {
        inv_mass: 1.0 / spec.impactor_mass,
        inv_inertia: [[0.0; 3]; 3],
        velocity: [0.0, 0.0, -spec.impactor_speed],
        angular_velocity: [0.0; 3],
    };
    let contact_point = spec.impact_point();
    let contact = ImpactContact {
        point_offset_a: [0.0; 3],
        point_offset_b: arr(dv(contact_point) - parent.pos),
        // From the impactor (A) into the slab (B).
        normal: [0.0, 0.0, -1.0],
        restitution: spec.restitution,
        friction: spec.friction,
    };
    let result = impact_impulse::resolve(&impactor, &slab, &contact)
        .map_err(|e| fracture_err("impact impulse", e))?;
    if result.separating || !result.normal_impulse.is_finite() || result.normal_impulse <= 0.0 {
        return Err(fracture_err("impact impulse", "bodies are not approaching"));
    }

    let impactor_after = dv(impactor.velocity) + dv(result.delta_v_a);
    let slab_vel = parent.vel + dv(result.delta_v_b);
    let slab_w = parent.ang_vel + dv(result.delta_w_b);
    let p_before = dv(impactor.velocity) * spec.impactor_mass + parent.vel * parent.mass;
    let p_after = impactor_after * spec.impactor_mass + slab_vel * parent.mass;
    let momentum_error = (p_after - p_before).length();
    if !momentum_error.is_finite()
        || momentum_error > MOMENTUM_TOLERANCE * p_before.length().max(1.0)
    {
        return Err(DestructionFractureError::Conservation(format!(
            "impact changed linear momentum by {momentum_error:e}"
        )));
    }
    if let Some(body) = world.bodies.get_mut(&parent_id) {
        body.vel = slab_vel;
        body.ang_vel = slab_w;
    }

    let contact_force = result.normal_impulse / spec.contact_duration;
    let applied_stress = contact_force / spec.contact_area;
    let crack = CrackGeometry::new(spec.crack_half_length, spec.geometry_factor)
        .map_err(|e| fracture_err("crack geometry", e))?;
    let k = stress_intensity(applied_stress, &crack).map_err(|e| fracture_err("griffith", e))?;
    let g = energy_release_rate(k, spec.youngs_modulus).map_err(|e| fracture_err("griffith", e))?;
    let a_c = critical_crack_length(
        spec.fracture_toughness,
        applied_stress,
        spec.geometry_factor,
    )
    .map_err(|e| fracture_err("griffith", e))?;

    Ok(ImpactOutcome {
        summary: ImpactSummary {
            contact_point,
            normal_impulse: result.normal_impulse,
            tangent_impulse: result.tangent_impulse,
            contact_force,
            impactor_velocity_after: arr(impactor_after),
            slab_velocity: arr(slab_vel),
            slab_angular_velocity: arr(slab_w),
            linear_momentum_error: momentum_error,
        },
        griffith: GriffithSummary {
            applied_stress,
            stress_intensity: k,
            fracture_toughness: spec.fracture_toughness,
            energy_release_rate: g,
            critical_crack_length: a_c,
            fractured: k >= spec.fracture_toughness,
        },
    })
}

// ------------------------------------------------------------- fracturing

/// Seeds on the slab mid-plane `z = 0`, Weibull-distributed around the impact.
fn place_seeds(spec: &DestructionFractureSpec, fractured: bool) -> FractureResult<FragmentStats> {
    let [hx, hy, _] = spec.half_extents;
    let (min, max) = spec.slab_bounds();
    let centre_y = spec.ground_clearance + hy;
    let scale = spec.fragment_scale * hx.min(hy);
    let dist = SizeDistribution::Weibull {
        scale,
        shape: spec.fragment_shape,
    };
    let distribution_mean = dist
        .mean()
        .map_err(|e| fracture_err("fragment distribution", e))?;
    if !fractured {
        return Ok(FragmentStats {
            weibull_scale: scale,
            weibull_shape: spec.fragment_shape,
            distribution_mean,
            mean_seed_radius: 0.0,
            rejected_draws: 0,
            seeds: vec![[0.0, centre_y, 0.0]],
        });
    }
    let mut sampler =
        FragmentSampler::new(dist, spec.seed).map_err(|e| fracture_err("fragment sampler", e))?;
    let mut angles = SplitMix64::new(spec.seed ^ 0x9E37_79B9_7F4A_7C15);
    let impact = spec.impact_point();
    let margin_x = 0.04 * hx;
    let margin_y = 0.04 * hy;
    let n = spec.fragment_count;
    // Minimum spacing keeps every cell a well-shaped prism.
    let min_spacing = 0.35 * (4.0 * hx * hy / n as f64).sqrt();
    let max_draws = 512 * n;
    let mut seeds: Vec<[f64; 3]> = Vec::with_capacity(n);
    let mut radius_sum = 0.0;
    let mut rejected = 0_u32;
    let mut draws = 0_usize;
    while seeds.len() < n {
        if draws >= max_draws {
            return Err(fracture_err(
                "seed placement",
                format!(
                    "placed only {} of {n} seeds after {max_draws} draws; lower fragment_count or raise fragment_scale",
                    seeds.len()
                ),
            ));
        }
        draws += 1;
        let r = sampler.sample();
        let theta = std::f64::consts::TAU * angles.next_open_01();
        if !r.is_finite() {
            return Err(fracture_err("seed placement", "non-finite fragment radius"));
        }
        let x = impact[0] + r * theta.cos();
        let y = impact[1] + r * theta.sin();
        let inside = x > min[0] + margin_x
            && x < max[0] - margin_x
            && y > min[1] + margin_y
            && y < max[1] - margin_y;
        let spaced = seeds.iter().all(|s| {
            let (dx, dy) = (s[0] - x, s[1] - y);
            dx * dx + dy * dy >= min_spacing * min_spacing
        });
        if inside && spaced {
            seeds.push([x, y, 0.0]);
            radius_sum += r;
        } else {
            rejected += 1;
        }
    }
    Ok(FragmentStats {
        weibull_scale: scale,
        weibull_shape: spec.fragment_shape,
        distribution_mean,
        mean_seed_radius: radius_sum / n as f64,
        rejected_draws: rejected,
        seeds,
    })
}

/// Shared face between two cells: the vertices of `a` that coincide with a
/// vertex of `b`, if they span a non-degenerate polygon.
fn shared_face(a: &ConvexCell, b: &ConvexCell, eps: f64) -> Option<Vec<DVec3>> {
    let shared: Vec<DVec3> = a
        .vertices
        .iter()
        .copied()
        .filter(|&va| b.vertices.iter().any(|&vb| (va - vb).length() <= eps))
        .collect();
    if shared.len() < 3 {
        return None;
    }
    Some(shared)
}

/// Three well-spread, non-collinear points of a face polygon.
fn face_triangle(points: &[DVec3]) -> Option<[DVec3; 3]> {
    let p0 = *points.first()?;
    let p1 = points
        .iter()
        .copied()
        .max_by(|x, y| (*x - p0).length_sq().total_cmp(&(*y - p0).length_sq()))?;
    let axis = p1 - p0;
    let p2 = points.iter().copied().max_by(|x, y| {
        axis.cross(*x - p0)
            .length_sq()
            .total_cmp(&axis.cross(*y - p0).length_sq())
    })?;
    let area2 = axis.cross(p2 - p0).length();
    (area2 > 1.0e-9 * axis.length_sq().max(1.0e-12)).then_some([p0, p1, p2])
}

struct Fractured {
    world: RigidWorldState,
    cells: Vec<ConvexCell>,
    chunk_ids: Vec<u64>,
    parent_mass: f64,
    parent_volume: f64,
    mass_error: f64,
    volume_error: f64,
    handoff_momentum_error: f64,
    welds: Vec<WeldBond>,
    weld_triangles: Vec<[DVec3; 3]>,
    islands: Vec<DebrisIsland>,
    chunk_island: Vec<usize>,
}

fn fracture_slab(
    spec: &DestructionFractureSpec,
    cfg: &DestructionConfig,
    mut world: RigidWorldState,
    parent_id: u64,
    impact: &ImpactSummary,
    seeds: &[[f64; 3]],
) -> FractureResult<Fractured> {
    let (min, max) = spec.slab_bounds();
    let parent = world
        .bodies
        .get(&parent_id)
        .ok_or_else(|| fracture_err("handoff", "slab body missing"))?
        .clone();
    let seed_vecs: Vec<DVec3> = seeds.iter().map(|&s| dv(s)).collect();
    let cells = fracture_box_voronoi(dv(min), dv(max), &seed_vecs, spec.density, cfg)
        .map_err(|e| fracture_err("voronoi", e))?;
    if cells.len() != seeds.len() {
        return Err(fracture_err(
            "voronoi",
            format!("{} cells for {} seeds", cells.len(), seeds.len()),
        ));
    }
    let (p_before, _) = world.total_momentum();
    let chunk_ids = handoff_fracture_transactional(&mut world, parent_id, &cells, cfg)
        .map_err(|e| fracture_err("handoff", e))?;
    let (p_after, _) = world.total_momentum();
    let handoff_momentum_error = (p_after - p_before).length();
    if !handoff_momentum_error.is_finite()
        || handoff_momentum_error > MOMENTUM_TOLERANCE * p_before.length().max(1.0)
    {
        return Err(DestructionFractureError::Conservation(format!(
            "handoff changed linear momentum by {handoff_momentum_error:e}"
        )));
    }

    let mut mass = 0.0;
    let mut volume = 0.0;
    for id in &chunk_ids {
        let b = world
            .bodies
            .get(id)
            .ok_or_else(|| fracture_err("handoff", format!("chunk {id} missing")))?;
        mass += b.mass;
        volume += b.volume;
    }
    let mass_error = (mass - parent.mass).abs() / parent.mass;
    let volume_error = (volume - parent.volume).abs() / parent.volume;
    if !(mass_error <= CONSERVATION_TOLERANCE && volume_error <= CONSERVATION_TOLERANCE) {
        return Err(DestructionFractureError::Conservation(format!(
            "chunks lost mass/volume (relative errors {mass_error:e} / {volume_error:e})"
        )));
    }

    // Weld every pair of face-adjacent chunks.
    let diag = (dv(max) - dv(min)).length();
    let eps = 1.0e-7 * diag;
    let contact = dv(impact.contact_point);
    let mut welds = Vec::new();
    let mut weld_triangles = Vec::new();
    let mut loads = Vec::new();
    for i in 0..cells.len() {
        for j in (i + 1)..cells.len() {
            let Some(face) = shared_face(&cells[i], &cells[j], eps) else {
                continue;
            };
            let Some(tri) = face_triangle(&face) else {
                continue;
            };
            let centroid =
                face.iter().fold(DVec3::ZERO, |acc, &p| acc + p) * (1.0 / face.len() as f64);
            let face_radius = face
                .iter()
                .map(|&p| (p - centroid).length())
                .fold(0.0, f64::max);
            let distance = (centroid - contact).length();
            let force = impact.contact_force * (-distance / spec.load_decay_length).exp();
            let torque = force * face_radius;
            let joint_id = add_weld_joint(
                &mut world,
                chunk_ids[i],
                chunk_ids[j],
                spec.weld_force_threshold,
                spec.weld_torque_threshold,
                cfg,
            )
            .map_err(|e| fracture_err("weld joint", e))?;
            loads.push((joint_id, force, torque));
            welds.push(WeldBond {
                joint_id,
                chunk_a: i,
                chunk_b: j,
                face_centroid: arr(centroid),
                load_force: force,
                load_torque: torque,
                broken: false,
            });
            weld_triangles.push(tri);
        }
    }
    evaluate_joint_failures(&mut world, &loads).map_err(|e| fracture_err("weld failure", e))?;
    for w in &mut welds {
        w.broken = world
            .joints
            .get(&w.joint_id)
            .ok_or_else(|| fracture_err("weld failure", format!("joint {} missing", w.joint_id)))?
            .broken;
    }

    let index_of: BTreeMap<u64, usize> = chunk_ids
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, i))
        .collect();
    let mut chunk_island = vec![usize::MAX; chunk_ids.len()];
    let mut islands = Vec::new();
    for (k, comp) in connected_components(&world).into_iter().enumerate() {
        let mut chunks = Vec::with_capacity(comp.body_ids.len());
        for id in &comp.body_ids {
            let &i = index_of
                .get(id)
                .ok_or_else(|| fracture_err("islands", format!("unknown body {id}")))?;
            chunk_island[i] = k;
            chunks.push(i);
        }
        chunks.sort_unstable();
        islands.push(DebrisIsland {
            chunks,
            mass: comp.total_mass,
            com: arr(comp.com),
        });
    }
    if chunk_island.contains(&usize::MAX) {
        return Err(fracture_err("islands", "chunk without an island"));
    }

    Ok(Fractured {
        world,
        cells,
        chunk_ids,
        parent_mass: parent.mass,
        parent_volume: parent.volume,
        mass_error,
        volume_error,
        handoff_momentum_error,
        welds,
        weld_triangles,
        islands,
        chunk_island,
    })
}

// ---------------------------------------------------------------- debris

struct DebrisRun {
    world: RigidWorld,
    bodies: Vec<BodyId>,
    rigid_joint_count: usize,
    steps: Vec<DebrisStep>,
    initial: DebrisStep,
}

fn rigid_settings(steps: u32) -> FractureResult<Rigid31Settings> {
    let mut settings =
        Rigid31Settings::parse_toml(RIGID_TOML).map_err(|e| sim_err("rigid settings", e))?;
    settings.rigid31_max_steps = settings.rigid31_max_steps.max(u64::from(steps));
    Ok(settings)
}

/// Window (seconds) over which settle detection measures net chunk motion.
pub const SETTLE_WINDOW_SECONDS: f64 = 0.25;

/// Samples energies and bounds, and records every chunk pose into `poses`.
fn sample_world(
    world: &RigidWorld,
    bodies: &[BodyId],
    step: u32,
    poses: &mut Vec<(RbVec3, RbQuat)>,
) -> FractureResult<DebrisStep> {
    let coord_max = world.settings.rigid31_coord_abs_max;
    let mut ke = 0.0;
    let mut pe = 0.0;
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for &id in bodies {
        let b = world.arena.get(id).map_err(|e| sim_err("sample", e))?;
        let m = b.kind.mass();
        let inertia = b.kind.inertia_local();
        let w_local = b.orientation.conjugate().rotate_vec3(b.angular_velocity);
        ke += 0.5 * m * b.linear_velocity.norm_sq()
            + 0.5
                * (inertia.x * w_local.x * w_local.x
                    + inertia.y * w_local.y * w_local.y
                    + inertia.z * w_local.z * w_local.z);
        pe += m * GRAVITY * b.position.y;
        poses.push((b.position, b.orientation));
        let aabb = b.world_aabb(coord_max);
        for (k, (l, h)) in rb_arr(aabb.min)
            .into_iter()
            .zip(rb_arr(aabb.max))
            .enumerate()
        {
            lo[k] = lo[k].min(l);
            hi[k] = hi[k].max(h);
        }
    }
    let mech = ke + pe;
    if !(ke.is_finite() && mech.is_finite() && lo.iter().chain(&hi).all(|v| v.is_finite())) {
        return Err(sim_err(
            "sample",
            format!("non-finite debris state at step {step}"),
        ));
    }
    Ok(DebrisStep {
        step,
        kinetic_energy: ke,
        mechanical_energy: mech,
        max_speed: 0.0,
        max_angular_speed: 0.0,
        aabb_min: lo,
        aabb_max: hi,
    })
}

fn simulate_debris(spec: &DestructionFractureSpec, fr: &Fractured) -> FractureResult<DebrisRun> {
    let settings = rigid_settings(spec.steps)?;
    let mut world = RigidWorld::with_backend(
        settings,
        RbVec3::new(0.0, -GRAVITY, 0.0),
        RigidBackend::BuiltinPgs,
    )
    .map_err(|e| sim_err("world", e))?;
    let mut ground = BodyDesc::static_plane(RbVec3::Y, 0.0);
    ground.friction = spec.friction;
    ground.restitution = spec.restitution;
    world.add_body(&ground).map_err(|e| sim_err("ground", e))?;

    let mut bodies = Vec::with_capacity(fr.chunk_ids.len());
    for id in &fr.chunk_ids {
        let c = fr
            .world
            .bodies
            .get(id)
            .ok_or_else(|| sim_err("chunk", format!("chunk {id} missing")))?;
        let mut desc = BodyDesc::dynamic_convex_hull(
            c.mass,
            c.local_vertices.iter().map(|&v| rb(v)).collect(),
            rb(c.pos),
        );
        desc.linear_velocity = rb(c.vel);
        desc.angular_velocity = rb(c.ang_vel);
        desc.friction = spec.friction;
        desc.restitution = spec.restitution;
        bodies.push(
            world
                .add_body(&desc)
                .map_err(|e| sim_err(&format!("chunk {id}"), e))?,
        );
    }

    // Intact welds: three zero-length distance joints across the shared face.
    let mut rigid_joint_count = 0;
    for (w, tri) in fr.welds.iter().zip(&fr.weld_triangles) {
        if w.broken {
            continue;
        }
        let pa = fr.world.bodies[&fr.chunk_ids[w.chunk_a]].pos;
        let pb = fr.world.bodies[&fr.chunk_ids[w.chunk_b]].pos;
        for &p in tri {
            world
                .add_joint(JointKind::Distance {
                    body_a: bodies[w.chunk_a],
                    body_b: bodies[w.chunk_b],
                    local_anchor_a: rb(p - pa),
                    local_anchor_b: rb(p - pb),
                    target_distance: 0.0,
                })
                .map_err(|e| sim_err("weld joint", e))?;
            rigid_joint_count += 1;
        }
    }

    let n = bodies.len();
    let mut poses = Vec::with_capacity(n * (spec.steps as usize + 1));
    let mut initial = sample_world(&world, &bodies, 0, &mut poses)?;
    let mut steps = Vec::with_capacity(spec.steps as usize);
    for step in 1..=spec.steps {
        world
            .step(spec.dt)
            .map_err(|e| sim_err(&format!("step {step}"), e))?;
        steps.push(sample_world(&world, &bodies, step, &mut poses)?);
    }

    // Net motion over a sliding window: resting-contact jitter cancels out,
    // sliding, tumbling and falling do not.
    let window = ((SETTLE_WINDOW_SECONDS / spec.dt).round() as usize).max(1);
    initial.max_speed = fr
        .chunk_ids
        .iter()
        .map(|id| fr.world.bodies[id].vel.length())
        .fold(0.0, f64::max);
    initial.max_angular_speed = fr
        .chunk_ids
        .iter()
        .map(|id| fr.world.bodies[id].ang_vel.length())
        .fold(0.0, f64::max);
    for (k, s) in steps.iter_mut().enumerate() {
        let t = k + 1;
        let t0 = t.saturating_sub(window);
        let span = (t - t0) as f64 * spec.dt;
        for i in 0..n {
            let (p0, q0) = poses[t0 * n + i];
            let (p1, q1) = poses[t * n + i];
            let dq = q0.conjugate().mul_quat(q1);
            let vec_part = (dq.x * dq.x + dq.y * dq.y + dq.z * dq.z).sqrt();
            s.max_speed = s.max_speed.max((p1 - p0).norm() / span);
            s.max_angular_speed = s
                .max_angular_speed
                .max(2.0 * vec_part.atan2(dq.w.abs()) / span);
        }
    }
    Ok(DebrisRun {
        world,
        bodies,
        rigid_joint_count,
        steps,
        initial,
    })
}

fn settle_step(spec: &DestructionFractureSpec, steps: &[DebrisStep]) -> Option<u32> {
    let resting = |s: &DebrisStep| {
        s.max_speed < spec.settle_speed && s.max_angular_speed < spec.settle_angular_speed
    };
    let last_moving = steps.iter().rposition(|s| !resting(s));
    match last_moving {
        None => steps.first().map(|s| s.step),
        Some(i) => steps.get(i + 1).map(|s| s.step),
    }
}

// ---------------------------------------------------------------- preview

/// Fill colour of chunk `index` in the preview (golden-angle hue wheel).
pub fn chunk_color(index: usize) -> [u8; 3] {
    let h = (index as f64 * 0.618_033_988_749_895).fract() * 6.0;
    let (s, v) = (0.6, 0.92);
    let c = v * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let q = |f: f64| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    [q(r), q(g), q(b)]
}

fn edge_color(c: [u8; 3]) -> [u8; 3] {
    [c[0] / 2, c[1] / 2, c[2] / 2]
}

/// 2D convex hull (Andrew's monotone chain), counter-clockwise.
fn hull_2d(mut pts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let cross = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    };
    let mut lower: Vec<[f64; 2]> = Vec::new();
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<[f64; 2]> = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

struct Canvas {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Self {
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..(width as usize * height as usize) {
            rgba.extend_from_slice(&[
                PREVIEW_BACKGROUND[0],
                PREVIEW_BACKGROUND[1],
                PREVIEW_BACKGROUND[2],
                255,
            ]);
        }
        Self {
            width,
            height,
            rgba,
        }
    }

    fn put(&mut self, x: i64, y: i64, c: [u8; 3]) {
        if x < 0 || y < 0 || x >= i64::from(self.width) || y >= i64::from(self.height) {
            return;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.rgba[i..i + 3].copy_from_slice(&c);
        self.rgba[i + 3] = 255;
    }

    /// Fills a CCW convex polygon (pixel coordinates), darkening a 1 px rim.
    fn fill_convex(&mut self, poly: &[[f64; 2]], fill: [u8; 3], x_range: (i64, i64)) {
        if poly.len() < 3 {
            return;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for p in poly {
            x0 = x0.min(p[0]);
            y0 = y0.min(p[1]);
            x1 = x1.max(p[0]);
            y1 = y1.max(p[1]);
        }
        let xs = (x0.floor() as i64).max(x_range.0);
        let xe = (x1.ceil() as i64).min(x_range.1 - 1);
        let ys = (y0.floor() as i64).max(0);
        let ye = (y1.ceil() as i64).min(i64::from(self.height) - 1);
        let edge = edge_color(fill);
        for py in ys..=ye {
            for px in xs..=xe {
                let (cx, cy) = (px as f64 + 0.5, py as f64 + 0.5);
                let mut min_d = f64::INFINITY;
                for k in 0..poly.len() {
                    let a = poly[k];
                    let b = poly[(k + 1) % poly.len()];
                    let (ex, ey) = (b[0] - a[0], b[1] - a[1]);
                    let len = (ex * ex + ey * ey).sqrt();
                    if len <= 1e-12 {
                        continue;
                    }
                    // Inside of a CCW polygon is to the left of each edge.
                    let d = (ex * (cy - a[1]) - ey * (cx - a[0])) / len;
                    min_d = min_d.min(d);
                }
                if min_d >= 0.0 {
                    self.put(px, py, if min_d < 1.0 { edge } else { fill });
                }
            }
        }
    }
}

/// Uniform fit of world-space 2D bounds into a panel, `v` axis pointing up.
struct PanelMap {
    x_off: f64,
    scale: f64,
    cx: f64,
    cy: f64,
    pw: f64,
    ph: f64,
}

impl PanelMap {
    fn fit(x_off: u32, pw: u32, ph: u32, lo: [f64; 2], hi: [f64; 2]) -> Self {
        let m = f64::from(PREVIEW_MARGIN);
        let (pwf, phf) = (f64::from(pw), f64::from(ph));
        let bw = (hi[0] - lo[0]).max(1e-6);
        let bh = (hi[1] - lo[1]).max(1e-6);
        let scale = ((pwf - 2.0 * m) / bw).min((phf - 2.0 * m) / bh).max(1e-6);
        Self {
            x_off: f64::from(x_off),
            scale,
            cx: 0.5 * (lo[0] + hi[0]),
            cy: 0.5 * (lo[1] + hi[1]),
            pw: pwf,
            ph: phf,
        }
    }

    fn map(&self, u: f64, v: f64) -> [f64; 2] {
        [
            self.x_off + 0.5 * self.pw + (u - self.cx) * self.scale,
            0.5 * self.ph - (v - self.cy) * self.scale,
        ]
    }
}

fn bounds_2d<'a>(pts: impl Iterator<Item = &'a [f64; 2]>) -> ([f64; 2], [f64; 2]) {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for p in pts {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    (lo, hi)
}

/// Left panel: front view (x right, y up) of the fractured slab at impact
/// with the impact marker. Right panel: top view (x right, -z up) of the
/// debris after the last step, drawn lowest-first.
fn render_preview(
    spec: &DestructionFractureSpec,
    fr: &Fractured,
    run: &DebrisRun,
) -> FractureResult<Vec<u8>> {
    let (w, h) = (spec.preview_width, spec.preview_height);
    let half = w / 2;
    let mut canvas = Canvas::new(w, h);

    // Front view of the initial chunks.
    let front: Vec<Vec<[f64; 2]>> = fr
        .cells
        .iter()
        .map(|c| c.vertices.iter().map(|v| [v.x, v.y]).collect())
        .collect();
    let (lo, hi) = bounds_2d(front.iter().flatten());
    let map = PanelMap::fit(0, half, h, lo, hi);
    for (i, pts) in front.iter().enumerate() {
        let poly = hull_2d(pts.iter().map(|p| map.map(p[0], p[1])).collect());
        canvas.fill_convex(&poly, chunk_color(i), (0, i64::from(half)));
    }
    let ip = spec.impact_point();
    let [mx, my] = map.map(ip[0], ip[1]);
    let (mx, my) = (mx.floor() as i64, my.floor() as i64);
    for d in -4..=4_i64 {
        canvas.put(mx + d, my, IMPACT_MARKER);
        canvas.put(mx, my + d, IMPACT_MARKER);
    }

    // Top view of the final debris.
    let mut top: Vec<(f64, usize, Vec<[f64; 2]>)> = Vec::with_capacity(run.bodies.len());
    for (i, &id) in run.bodies.iter().enumerate() {
        let b = run.world.arena.get(id).map_err(|e| sim_err("preview", e))?;
        let Shape::ConvexHull { vertices } = &b.shape else {
            return Err(DestructionFractureError::Render(format!(
                "chunk {i} is not a convex hull"
            )));
        };
        let q: RbQuat = b.orientation;
        let pts = vertices
            .iter()
            .map(|&v| {
                let p = b.position + q.rotate_vec3(v);
                [p.x, -p.z]
            })
            .collect();
        top.push((b.position.y, i, pts));
    }
    top.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let (lo, hi) = bounds_2d(top.iter().flat_map(|t| t.2.iter()));
    let map = PanelMap::fit(half, w - half, h, lo, hi);
    for (_, i, pts) in &top {
        let poly = hull_2d(pts.iter().map(|p| map.map(p[0], p[1])).collect());
        canvas.fill_convex(&poly, chunk_color(*i), (i64::from(half), i64::from(w)));
    }
    for y in 0..i64::from(h) {
        canvas.put(i64::from(half), y, PREVIEW_SEPARATOR);
    }
    if canvas.rgba.len() != w as usize * h as usize * 4 {
        return Err(DestructionFractureError::Render(
            "canvas size mismatch".into(),
        ));
    }
    Ok(canvas.rgba)
}

// ------------------------------------------------------------------- JSON

fn fixed(v: f64) -> String {
    if v.is_finite() {
        let s = format!("{v:.6}");
        if s.trim_start_matches('-')
            .bytes()
            .all(|b| b == b'0' || b == b'.')
        {
            s.trim_start_matches('-').to_string()
        } else {
            s
        }
    } else {
        "null".to_string()
    }
}

fn sci(v: f64) -> String {
    if v.is_finite() {
        if v == 0.0 {
            "0.0".to_string()
        } else {
            format!("{v:.9e}")
        }
    } else {
        "null".to_string()
    }
}

fn vec3(v: [f64; 3]) -> String {
    format!("[{}, {}, {}]", fixed(v[0]), fixed(v[1]), fixed(v[2]))
}

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn opt_u32(v: Option<u32>) -> String {
    v.map_or_else(|| "null".to_string(), |s| s.to_string())
}

#[allow(clippy::too_many_arguments)]
fn report_json(
    spec: &DestructionFractureSpec,
    impact: &ImpactSummary,
    griffith: &GriffithSummary,
    frag: &FragmentStats,
    fr: &Fractured,
    chunks: &[FractureChunk],
    run: &DebrisRun,
    settle: Option<u32>,
    swept: ([f64; 3], [f64; 3]),
) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_str(REPORT_SCHEMA));
    let _ = writeln!(o, "  \"name\": {},", json_str(&spec.name));
    let (min, max) = spec.slab_bounds();
    let _ = writeln!(
        o,
        "  \"slab\": {{\"min\": {}, \"max\": {}, \"density\": {}, \"mass\": {}, \"volume\": {}}},",
        vec3(min),
        vec3(max),
        fixed(spec.density),
        fixed(fr.parent_mass),
        fixed(fr.parent_volume)
    );
    let _ = writeln!(
        o,
        "  \"impact\": {{\"impactor_mass\": {}, \"impactor_speed\": {}, \"contact_point\": {}, \"normal_impulse\": {}, \"tangent_impulse\": {}, \"contact_force\": {}, \"impactor_velocity_after\": {}, \"slab_velocity\": {}, \"slab_angular_velocity\": {}, \"linear_momentum_error\": {}}},",
        fixed(spec.impactor_mass),
        fixed(spec.impactor_speed),
        vec3(impact.contact_point),
        fixed(impact.normal_impulse),
        vec3(impact.tangent_impulse),
        fixed(impact.contact_force),
        vec3(impact.impactor_velocity_after),
        vec3(impact.slab_velocity),
        vec3(impact.slab_angular_velocity),
        sci(impact.linear_momentum_error)
    );
    let _ = writeln!(
        o,
        "  \"griffith\": {{\"applied_stress\": {}, \"stress_intensity\": {}, \"fracture_toughness\": {}, \"energy_release_rate\": {}, \"critical_crack_length\": {}, \"fractured\": {}}},",
        sci(griffith.applied_stress),
        sci(griffith.stress_intensity),
        sci(griffith.fracture_toughness),
        sci(griffith.energy_release_rate),
        sci(griffith.critical_crack_length),
        griffith.fractured
    );
    let seeds: Vec<String> = frag.seeds.iter().map(|&s| vec3(s)).collect();
    let _ = writeln!(
        o,
        "  \"fragments\": {{\"seed\": {}, \"weibull_scale\": {}, \"weibull_shape\": {}, \"distribution_mean\": {}, \"mean_seed_radius\": {}, \"rejected_draws\": {}, \"seeds\": [{}]}},",
        spec.seed,
        fixed(frag.weibull_scale),
        fixed(frag.weibull_shape),
        fixed(frag.distribution_mean),
        fixed(frag.mean_seed_radius),
        frag.rejected_draws,
        seeds.join(", ")
    );
    let _ = writeln!(
        o,
        "  \"conservation\": {{\"mass_error\": {}, \"volume_error\": {}, \"handoff_momentum_error\": {}}},",
        sci(fr.mass_error),
        sci(fr.volume_error),
        sci(fr.handoff_momentum_error)
    );
    let rows: Vec<String> = chunks
        .iter()
        .map(|c| {
            format!(
                "{{\"index\": {}, \"body_id\": {}, \"seed_id\": {}, \"mass\": {}, \"volume\": {}, \"vertices\": {}, \"island\": {}, \"initial_com\": {}, \"initial_velocity\": {}, \"final_position\": {}, \"final_speed\": {}, \"final_angular_speed\": {}}}",
                c.index,
                c.body_id,
                c.seed_id,
                fixed(c.mass),
                fixed(c.volume),
                c.vertex_count,
                c.island,
                vec3(c.initial_com),
                vec3(c.initial_velocity),
                vec3(c.final_position),
                fixed(c.final_speed),
                fixed(c.final_angular_speed)
            )
        })
        .collect();
    let _ = writeln!(o, "  \"chunks\": [\n    {}\n  ],", rows.join(",\n    "));
    let rows: Vec<String> = fr
        .welds
        .iter()
        .map(|w| {
            format!(
                "{{\"joint_id\": {}, \"chunk_a\": {}, \"chunk_b\": {}, \"face_centroid\": {}, \"load_force\": {}, \"load_torque\": {}, \"broken\": {}}}",
                w.joint_id,
                w.chunk_a,
                w.chunk_b,
                vec3(w.face_centroid),
                fixed(w.load_force),
                fixed(w.load_torque),
                w.broken
            )
        })
        .collect();
    if rows.is_empty() {
        o.push_str("  \"welds\": [],\n");
    } else {
        let _ = writeln!(o, "  \"welds\": [\n    {}\n  ],", rows.join(",\n    "));
    }
    let rows: Vec<String> = fr
        .islands
        .iter()
        .map(|is| {
            let ids: Vec<String> = is.chunks.iter().map(usize::to_string).collect();
            format!(
                "{{\"chunks\": [{}], \"mass\": {}, \"com\": {}}}",
                ids.join(", "),
                fixed(is.mass),
                vec3(is.com)
            )
        })
        .collect();
    let _ = writeln!(o, "  \"islands\": [\n    {}\n  ],", rows.join(",\n    "));
    let last = run.steps.last().unwrap_or(&run.initial);
    let max_ke = run
        .steps
        .iter()
        .map(|s| s.kinetic_energy)
        .fold(run.initial.kinetic_energy, f64::max);
    let max_me = run
        .steps
        .iter()
        .map(|s| s.mechanical_energy)
        .fold(run.initial.mechanical_energy, f64::max);
    let _ = writeln!(
        o,
        "  \"simulation\": {{\"backend\": \"builtin_pgs\", \"steps\": {}, \"dt\": {}, \"gravity\": {}, \"rigid_joints\": {}, \"initial_kinetic_energy\": {}, \"max_kinetic_energy\": {}, \"final_kinetic_energy\": {}, \"initial_mechanical_energy\": {}, \"max_mechanical_energy\": {}, \"final_mechanical_energy\": {}, \"settle_speed\": {}, \"settle_angular_speed\": {}, \"settle_step\": {}, \"initial_aabb\": [{}, {}], \"final_aabb\": [{}, {}], \"swept_aabb\": [{}, {}]}},",
        spec.steps,
        sci(spec.dt),
        fixed(GRAVITY),
        run.rigid_joint_count,
        fixed(run.initial.kinetic_energy),
        fixed(max_ke),
        fixed(last.kinetic_energy),
        fixed(run.initial.mechanical_energy),
        fixed(max_me),
        fixed(last.mechanical_energy),
        fixed(spec.settle_speed),
        fixed(spec.settle_angular_speed),
        opt_u32(settle),
        vec3(run.initial.aabb_min),
        vec3(run.initial.aabb_max),
        vec3(last.aabb_min),
        vec3(last.aabb_max),
        vec3(swept.0),
        vec3(swept.1)
    );
    let ke: Vec<String> = run.steps.iter().map(|s| fixed(s.kinetic_energy)).collect();
    let _ = writeln!(o, "  \"kinetic_energy\": [{}],", ke.join(", "));
    let _ = writeln!(
        o,
        "  \"preview\": {{\"width\": {}, \"height\": {}}}",
        spec.preview_width, spec.preview_height
    );
    o.push_str("}\n");
    o
}

fn manifest_json(
    spec: &DestructionFractureSpec,
    griffith: &GriffithSummary,
    chunk_count: usize,
    entries: &[(&'static str, String, AssetKind, Vec<u8>)],
) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_str(MANIFEST_SCHEMA));
    let _ = writeln!(o, "  \"name\": {},", json_str(&spec.name));
    let _ = writeln!(o, "  \"source\": \"destruction\",");
    let _ = writeln!(o, "  \"fractured\": {},", griffith.fractured);
    let _ = writeln!(o, "  \"chunks\": {chunk_count},");
    let rows: Vec<String> = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            format!(
                "{{\"role\": {}, \"file\": {}, \"kind\": {}, \"bytes\": {}, \"sha256\": {}}}",
                json_str(role),
                json_str(file),
                json_str(kind.as_str()),
                bytes.len(),
                json_str(&sha256_hex(bytes))
            )
        })
        .collect();
    let _ = writeln!(o, "  \"artifacts\": [\n    {}\n  ]", rows.join(",\n    "));
    o.push_str("}\n");
    o
}

// ------------------------------------------------------------ artifact I/O

fn io_err(path: &Path, e: std::io::Error) -> DestructionFractureError {
    DestructionFractureError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> DestructionFractureError {
    DestructionFractureError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rebuilds `path` from its components, dropping trailing `/` and `/.`.
///
/// POSIX resolves a trailing `/` or `/.` through a final symlink, so
/// `lstat("link/")` reports the target directory; every path checked for
/// symlinks goes through here first. An empty result is refused.
fn normalize_path(path: &Path) -> FractureResult<PathBuf> {
    let normalized: PathBuf = path.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(io_msg(path, "empty path"));
    }
    Ok(normalized)
}

/// `symlink_metadata` of `path` without following links, `None` if absent.
fn lstat(path: &Path) -> FractureResult<Option<std::fs::Metadata>> {
    let path = normalize_path(path)?;
    match std::fs::symlink_metadata(&path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&path, e)),
    }
}

/// Fails unless `path` is a real directory (not a symlink to one).
fn require_real_dir(path: &Path, meta: &std::fs::Metadata) -> FractureResult<()> {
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

/// Creates `dir` and any missing parents one level at a time, refusing any
/// existing ancestor that is a symbolic link (checked before creating).
fn create_real_dir_all(dir: &Path) -> FractureResult<()> {
    let dir = normalize_path(dir)?;
    let mut missing: Vec<&Path> = Vec::new();
    let mut found_existing = false;
    for cur in dir.ancestors() {
        if cur.as_os_str().is_empty() {
            break;
        }
        match lstat(cur)? {
            Some(meta) => {
                require_real_dir(cur, &meta)?;
                found_existing = true;
            }
            None if found_existing => {
                return Err(io_msg(cur, "ancestor vanished during directory checks"));
            }
            None => missing.push(cur),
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
fn create_staging_dir(out_dir: &Path, name: &str) -> FractureResult<PathBuf> {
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

fn require_real_ancestors(dir: &Path) -> FractureResult<()> {
    let mut prefix = PathBuf::new();
    for component in dir.components() {
        prefix.push(component);
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let meta = lstat(&prefix)?.ok_or_else(|| io_msg(&prefix, "directory disappeared"))?;
        require_real_dir(&prefix, &meta)?;
    }
    Ok(())
}

/// The stage can also contain an un-restored original, or a file deposited
/// independently during publication. Clean up only entries we still own.
#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, std::fs::Metadata>,
    previous: bool,
    retain: bool,
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> FractureResult<&std::fs::Metadata> {
        let changed = || io_msg(path, "staging file missing or changed");
        let ours = self.files.get(path).ok_or_else(changed)?;
        let current = lstat(path)?.ok_or_else(changed)?;
        if !Self::same_file(ours, &current) {
            return Err(changed());
        }
        Ok(ours)
    }

    fn same_object(ours: &std::fs::Metadata, current: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ours.dev() == current.dev() && ours.ino() == current.ino()
        }
        #[cfg(not(unix))]
        {
            ours.created().ok() == current.created().ok()
        }
    }

    fn same_file(ours: &std::fs::Metadata, current: &std::fs::Metadata) -> bool {
        current.is_file()
            && Self::same_object(ours, current)
            && ours.len() == current.len()
            && ours.modified().ok() == current.modified().ok()
    }

    fn rename_tracked(
        source: &Path,
        target: &Path,
        expected: &std::fs::Metadata,
    ) -> std::io::Result<std::fs::Metadata> {
        // NTFS can give a renamed file the creation time of a recent
        // occupant. Capture the new identity from the same open object,
        // not from a path which could already have changed hands.
        #[cfg(windows)]
        let handle = {
            use std::os::windows::fs::OpenOptionsExt;
            let file = std::fs::OpenOptions::new().access_mode(0).open(source)?;
            if !Self::same_file(expected, &file.metadata()?) {
                return Err(std::io::Error::other("file changed before rename"));
            }
            file
        };
        std::fs::rename(source, target)?;
        // Never turn a completed move into an unrecorded failure. If the
        // refresh fails, retain the pre-move snapshot for strict checks.
        #[cfg(windows)]
        if let Ok(after) = handle.metadata() {
            return Ok(after);
        }
        Ok(expected.clone())
    }

    fn finish(&self, staging: &Path) -> FractureResult<()> {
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

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> FractureResult<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_err(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    // A path lookup after close alone might adopt another writer's file.
    // Compare against the open handle, then track the final timestamp.
    let owned = f.metadata().map_err(|e| io_err(path, e))?;
    drop(f);
    let meta = lstat(path)?.ok_or_else(|| io_msg(path, "staged file disappeared"))?;
    if !meta.is_file() || !StageCleanup::same_object(&owned, &meta) || owned.len() != meta.len() {
        return Err(io_msg(path, "staged file changed during write"));
    }
    cleanup.files.insert(path.to_owned(), meta);
    written.map_err(|e| io_err(path, e))
}

/// Writes `files` into `job_dir` (= `out_dir/<name>`) all-or-nothing.
///
/// Symlinks are refused on `out_dir`, its ancestors, the job directory and
/// every artifact target. Files are staged in a private directory; a fresh
/// job directory is renamed into place in one step, while an existing one has
/// each target swapped in by rename with the previous file kept as a backup,
/// restoring the old bytes on failure. If another writer or permissions
/// prevent restoration, the error identifies the retained backup.
fn write_artifacts_atomically(
    out_dir: &Path,
    job_dir: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> FractureResult<()> {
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
        if let Err(DestructionFractureError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Fracture published, cleanup failed: {error}"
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
) -> FractureResult<()> {
    for (file, bytes) in files {
        #[cfg(test)]
        if files.last().is_some_and(|(last, _)| last == file) {
            rollback_tests::before_last_write(&staging.join(file));
        }
        require_real_ancestors(staging)?;
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        require_real_ancestors(staging)?;
        let entries = std::fs::read_dir(staging).map_err(|e| io_err(staging, e))?;
        for item in entries {
            let path = item.map_err(|e| io_err(staging, e))?.path();
            if !cleanup.files.contains_key(&path) {
                return Err(io_msg(&path, "unexpected entry in staging directory"));
            }
        }
        for path in cleanup.files.keys() {
            cleanup.check_file(path)?;
        }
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
                let meta = StageCleanup::rename_tracked(&target, &previous, &meta)
                    .map_err(|e| io_err(&target, e))?;
                cleanup.files.insert(previous.clone(), meta);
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
            let staged_meta = cleanup.check_file(&staged)?;
            let meta = StageCleanup::rename_tracked(&staged, &target, staged_meta)
                .map_err(|e| io_err(&target, e))?;
            cleanup.files.remove(&staged);
            done.last_mut().unwrap().2 = Some((bytes, meta));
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
                let (expected, owned) = installed.as_ref().ok_or_else(changed)?;
                if !StageCleanup::same_file(owned, meta) || meta.len() != expected.len() as u64 {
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
            if let DestructionFractureError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// -------------------------------------------------------------- entry point

/// File names of the three artifacts for a job name, in [`ROLES`] order.
pub fn artifact_file_names(name: &str) -> [String; 3] {
    [
        format!("{name}_fracture.json"),
        format!("{name}_preview.png"),
        format!("{name}_manifest.json"),
    ]
}

/// Runs impact -> Griffith -> Voronoi fracture -> hand-off / welds ->
/// rigid-body debris simulation -> preview / report / manifest, writes the
/// artifacts to `out_dir/<name>/` and publishes them into `db`.
///
/// Fails closed: the spec and output path are validated and every artifact
/// is computed and self-checked before anything is written. Publication is
/// staged on a copy of `db`, the files are written all-or-nothing without
/// following symlinks, and `db` is only replaced once every file is in place.
pub fn run_destruction_fracture_bridge(
    spec: &DestructionFractureSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DestructionFractureReport, DestructionFractureError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;
    let cfg = destruction_config()?;

    // Impact + Griffith.
    let (min, max) = spec.slab_bounds();
    let mut world = RigidWorldState::new();
    let parent_id = world
        .spawn_box_body(dv(min), dv(max), DVec3::ZERO, DVec3::ZERO, spec.density)
        .map_err(|e| fracture_err("slab", e))?;
    let ImpactOutcome {
        summary: impact,
        griffith,
    } = resolve_impact(spec, &mut world, parent_id)?;

    // Fragment seeds, Voronoi fracture, hand-off and welds.
    let fragments = place_seeds(spec, griffith.fractured)?;
    let fr = fracture_slab(spec, &cfg, world, parent_id, &impact, &fragments.seeds)?;

    // Debris simulation.
    let run = simulate_debris(spec, &fr)?;
    let settle = settle_step(spec, &run.steps);
    let mut swept = (run.initial.aabb_min, run.initial.aabb_max);
    for s in &run.steps {
        for k in 0..3 {
            swept.0[k] = swept.0[k].min(s.aabb_min[k]);
            swept.1[k] = swept.1[k].max(s.aabb_max[k]);
        }
    }
    let mut chunks = Vec::with_capacity(fr.chunk_ids.len());
    for (i, (&cid, &bid)) in fr.chunk_ids.iter().zip(&run.bodies).enumerate() {
        let c = &fr.world.bodies[&cid];
        let b = run
            .world
            .arena
            .get(bid)
            .map_err(|e| sim_err("final state", e))?;
        chunks.push(FractureChunk {
            index: i,
            body_id: cid,
            seed_id: c.seed_id,
            mass: c.mass,
            volume: c.volume,
            vertex_count: c.local_vertices.len(),
            initial_com: arr(c.pos),
            initial_velocity: arr(c.vel),
            final_position: rb_arr(b.position),
            final_speed: b.linear_velocity.norm(),
            final_angular_speed: b.angular_velocity.norm(),
            island: fr.chunk_island[i],
        });
    }

    let rgba = render_preview(spec, &fr, &run)?;
    let png = mediaio::export_rgba_png_bytes(spec.preview_width, spec.preview_height, &rgba)
        .map_err(DestructionFractureError::Render)?;
    let report_text = report_json(
        spec, &impact, &griffith, &fragments, &fr, &chunks, &run, settle, swept,
    );

    let [report_file, png_file, manifest_file] = artifact_file_names(&spec.name);
    let mut entries: Vec<(&'static str, String, AssetKind, Vec<u8>)> = vec![
        (
            "report",
            report_file,
            AssetKind::Generic,
            report_text.clone().into_bytes(),
        ),
        ("preview", png_file, AssetKind::Texture, png),
    ];
    let manifest = manifest_json(spec, &griffith, chunks.len(), &entries);
    entries.push((
        "manifest",
        manifest_file,
        AssetKind::Generic,
        manifest.clone().into_bytes(),
    ));

    let job_dir = out_dir.join(&spec.name);
    let prefix = bridge_uri_prefix(&spec.name);

    // Publish into a staged copy of `db` first: any failure leaves the
    // caller's database untouched.
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for &(role, ref file, kind, ref bytes) in &entries {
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
            ("source".to_string(), "destruction".to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), kind, bytes.clone(), metadata);
        artifacts.push(FractureArtifact {
            role,
            file: file.clone(),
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
            .ok_or_else(|| DestructionFractureError::AssetDb(format!("{role} not published")))
    };
    let report_id = id("report")?;
    let preview_id = id("preview")?;
    let manifest_id = id("manifest")?;
    for (dependent, depends_on) in [
        (preview_id, report_id),
        (manifest_id, report_id),
        (manifest_id, preview_id),
    ] {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| DestructionFractureError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(DestructionFractureError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    let files: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(_, file, _, bytes)| (file.as_str(), bytes.as_slice()))
        .collect();
    write_artifacts_atomically(&out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    let last = run.steps.last().unwrap_or(&run.initial);
    let max_ke = run
        .steps
        .iter()
        .map(|s| s.kinetic_energy)
        .fold(run.initial.kinetic_energy, f64::max);
    let max_me = run
        .steps
        .iter()
        .map(|s| s.mechanical_energy)
        .fold(run.initial.mechanical_energy, f64::max);
    Ok(DestructionFractureReport {
        name: spec.name.clone(),
        out_dir: job_dir,
        griffith,
        impact,
        fragments,
        parent_mass: fr.parent_mass,
        parent_volume: fr.parent_volume,
        mass_error: fr.mass_error,
        volume_error: fr.volume_error,
        handoff_momentum_error: fr.handoff_momentum_error,
        rigid_joint_count: run.rigid_joint_count,
        initial_kinetic_energy: run.initial.kinetic_energy,
        initial_mechanical_energy: run.initial.mechanical_energy,
        max_kinetic_energy: max_ke,
        final_kinetic_energy: last.kinetic_energy,
        max_mechanical_energy: max_me,
        settle_step: settle,
        initial_aabb: (run.initial.aabb_min, run.initial.aabb_max),
        final_aabb: (last.aabb_min, last.aabb_max),
        swept_aabb: swept,
        preview_size: (spec.preview_width, spec.preview_height),
        report_json: report_text,
        manifest_json: manifest,
        artifacts,
        chunks,
        welds: fr.welds,
        islands: fr.islands,
        steps: run.steps,
    })
}

#[cfg(test)]
mod rollback_tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    // Synchronize a real filesystem change between backup and install. The
    // bridge still performs every I/O operation and decides its own outcome.
    type Change = fn(&Path, &Path);
    thread_local! {
        static CHANGE: Cell<Option<Change>> = const { Cell::new(None) };
        static OCCUPY_WRITE: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        if let Some(change) = CHANGE.take() {
            change(stage, target);
        }
    }

    pub(super) fn before_last_write(path: &Path) {
        if OCCUPY_WRITE.take() {
            fs::write(path, "not ours").unwrap();
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn rerun(change: Change, blocked: Option<&str>) {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fracture_rollback",
        ));
        let mut spec = DestructionFractureSpec::demo("wall");
        spec.steps = 9;
        let mut db = AssetDb::new();
        let first = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.out_dir;
        fs::write(job.join("notes"), "unchanged").unwrap();
        spec.steps += 1;
        CHANGE.set(Some(change));
        let error = run_destruction_fracture_bridge(&spec, &root.0, &mut db)
            .err()
            .expect("publication overwrote a late occupant");
        assert!(CHANGE.take().is_none(), "did not reach last install");
        assert!(matches!(error, DestructionFractureError::Io { .. }));
        assert!(db.records().eq(old.records()));
        for record in old.records() {
            assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            assert_eq!(db.dependents(record.id), old.dependents(record.id));
            assert_eq!(db.provenance(record.id), old.provenance(record.id));
        }
        assert_eq!(fs::read(job.join("notes")).unwrap(), b"unchanged");

        let mut retained = None;
        for art in &first.artifacts {
            let original = &old.get_by_uri(&art.uri).unwrap().payload;
            if Some(art.role) == blocked {
                let occupant = if art.path.is_dir() {
                    art.path.join("mine")
                } else {
                    art.path.clone()
                };
                assert_eq!(fs::read(occupant).unwrap(), b"foreign");
                let recovery = fs::read_dir(&root.0)
                    .unwrap()
                    .map(Result::unwrap)
                    .map(|entry| {
                        entry
                            .path()
                            .join(".previous")
                            .join(art.path.file_name().unwrap())
                    })
                    .find(|path| path.is_file())
                    .unwrap_or_else(|| panic!("lost previous {} after {error}", art.file));
                assert!(fs::read(&recovery).unwrap().as_slice() == original.as_slice());
                assert!(
                    error.to_string().contains(&recovery.display().to_string()),
                    "{error}"
                );
                fs::rename(&art.path, root.0.join("moved")).unwrap();
                retained = Some(recovery);
            } else {
                assert!(
                    fs::read(&art.path).unwrap().as_slice() == original.as_slice(),
                    "{}",
                    art.file
                );
            }
        }
        if blocked.is_none() {
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        }
        let retry = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(retry.report_json, first.report_json);
        assert_eq!(retry.steps.len(), spec.steps as usize);
        for art in &retry.artifacts {
            assert!(
                db.get_by_uri(&art.uri).unwrap().payload.as_slice() == fs::read(&art.path).unwrap()
            );
        }
        if let Some(recovery) = retained {
            let art = first.artifact(blocked.unwrap()).unwrap();
            assert!(
                fs::read(recovery).unwrap().as_slice()
                    == old.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
    }

    #[test]
    fn interrupted_manifest_restore_retains_and_reports_the_backup() {
        rerun(
            |_, target| {
                fs::create_dir(target).unwrap();
                fs::write(target.join("mine"), "foreign").unwrap();
            },
            Some("manifest"),
        );
    }

    #[test]
    fn regular_file_arriving_after_backup_is_preserved() {
        rerun(
            |_, target| {
                fs::write(target, "foreign").unwrap();
            },
            Some("manifest"),
        );
    }

    #[test]
    fn changed_report_survives_rollback_of_a_failed_manifest_install() {
        rerun(
            |stage, target| {
                fs::write(
                    target.parent().unwrap().join("wall_fracture.json"),
                    "foreign",
                )
                .unwrap();
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            },
            Some("report"),
        );
    }

    #[test]
    fn missing_last_staged_member_restores_every_original() {
        rerun(
            |stage, target| {
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            },
            None,
        );
    }

    #[cfg(unix)]
    #[test]
    fn denied_final_install_and_restore_report_all_originals() {
        use std::os::unix::fs::PermissionsExt;

        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fracture_rollback",
        ));
        let mut spec = DestructionFractureSpec::demo("wall");
        spec.steps = 9;
        let mut db = AssetDb::new();
        let first = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let permissions = first.out_dir.metadata().unwrap().permissions();
        spec.steps += 1;
        CHANGE.set(Some(|_, target| {
            fs::set_permissions(target.parent().unwrap(), fs::Permissions::from_mode(0o555))
                .unwrap();
        }));
        let failed = run_destruction_fracture_bridge(&spec, &root.0, &mut db);
        fs::set_permissions(&first.out_dir, permissions).unwrap();
        let error = failed
            .err()
            .expect("final install succeeded under a read-only directory")
            .to_string();
        assert!(CHANGE.take().is_none());
        assert!(db.records().eq(old.records()));
        for record in old.records() {
            assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            assert_eq!(db.dependents(record.id), old.dependents(record.id));
            assert_eq!(db.provenance(record.id), old.provenance(record.id));
        }
        let previous = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path().join(".previous"))
            .find(|path| path.is_dir())
            .expect("failed restorations lost their backups");
        let retry = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.report_json, retry.report_json);
        for art in &first.artifacts {
            let backup = previous.join(art.path.file_name().unwrap());
            assert!(error.contains(&backup.display().to_string()), "{error}");
            assert!(
                fs::read(backup).unwrap().as_slice()
                    == old.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
    }

    #[test]
    fn foreign_entry_in_previous_survives_cleanup_and_retry() {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fracture_rollback",
        ));
        let mut spec = DestructionFractureSpec::demo("wall");
        spec.steps = 9;
        let mut db = AssetDb::new();
        run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        spec.steps += 1;
        CHANGE.set(Some(|stage, _| {
            fs::write(stage.join(".previous/other"), "independent").unwrap();
        }));
        let second = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        assert!(CHANGE.take().is_none());
        let other = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path().join(".previous/other"))
            .find(|path| path.is_file())
            .expect("cleanup removed an unrelated file");
        assert_eq!(fs::read(&other).unwrap(), b"independent");
        let changed = second.artifact("report").unwrap();
        assert_eq!(
            fs::read_to_string(&changed.path).unwrap(),
            second.report_json
        );
        assert_eq!(
            db.get(changed.asset_id).unwrap().payload.as_slice(),
            second.report_json.as_bytes()
        );
        let retry = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        assert_eq!(second.manifest_json, retry.manifest_json);
        assert_eq!(fs::read(&other).unwrap(), b"independent");
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_failure_after_publication_reports_the_stage_and_adopts_assets() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        const CHILD: &str = "FORGE_TEST_FRACTURE_ROLLBACK_CLEANUP_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!(
                        "{}::cleanup_failure_after_publication_reports_the_stage_and_adopts_assets",
                        module_path!().split_once("::").unwrap().1
                    ),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&child.stderr);
            assert!(child.status.success(), "{stderr}");
            assert!(
                stderr.contains("cleanup") && stderr.contains(".wall.staging-"),
                "{stderr}"
            );
            return;
        }

        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fracture_rollback",
        ));
        let mut spec = DestructionFractureSpec::demo("wall");
        spec.steps = 9;
        let mut db = AssetDb::new();
        let first = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        spec.steps += 1;
        let permissions = root.0.metadata().unwrap().permissions();
        CHANGE.set(Some(|stage, _| {
            fs::set_permissions(stage.parent().unwrap(), fs::Permissions::from_mode(0o555))
                .unwrap();
        }));
        let result = run_destruction_fracture_bridge(&spec, &root.0, &mut db);
        fs::set_permissions(&root.0, permissions).unwrap();
        let second = result.unwrap();
        assert!(CHANGE.take().is_none());
        assert_eq!(
            fs::read_dir(&root.0).unwrap().count(),
            2,
            "staging removal must really fail"
        );
        assert_ne!(first.report_json, second.report_json);
        for art in &second.artifacts {
            assert!(
                db.get_by_uri(&art.uri).unwrap().payload.as_slice() == fs::read(&art.path).unwrap()
            );
        }
        let retry = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        assert_eq!(second.report_json, retry.report_json);
    }

    #[test]
    fn occupied_final_staged_write_preserves_all_outputs_and_foreign_bytes() {
        let root = Scratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "fracture_rollback",
        ));
        let mut spec = DestructionFractureSpec::demo("wall");
        spec.steps = 9;
        let mut db = AssetDb::new();
        let first = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        spec.steps += 1;
        OCCUPY_WRITE.set(true);
        let error = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap_err();
        assert!(!OCCUPY_WRITE.take());
        assert!(db.records().eq(old.records()));
        for art in &first.artifacts {
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == old.get(art.asset_id).unwrap().payload.as_slice(),
                "{}",
                art.file
            );
        }
        let name = first
            .artifact("manifest")
            .unwrap()
            .path
            .file_name()
            .unwrap();
        let other = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path())
            .find(|entry| *entry != first.out_dir)
            .expect("removed another writer's file")
            .join(name);
        assert_eq!(fs::read(&other).unwrap(), b"not ours");
        assert!(
            error.to_string().contains(&other.display().to_string()),
            "{error}"
        );
        let retry = run_destruction_fracture_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.report_json, retry.report_json);
        assert_eq!(fs::read(&other).unwrap(), b"not ours");
    }
}
