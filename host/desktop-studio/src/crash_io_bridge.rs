//! IW8-E: Crash-Sim IO <-> Crash-Sim-Core / AssetDb bridge.
//!
//! Exercises a deterministic, fail-closed roundtrip across [`crash_sim_core`] and
//! [`crash_sim_io`], then publishes the verified crash artifacts and SHA-256 manifest
//! transactionally to disk and [`asset_db::AssetDb`]:
//!
//! 1. Validates [`CrashIoBridgeSpec`] and `out_dir` fail-closed (finite floats, bounded
//!    grid dimensions / node counts / timesteps, portable names, no path traversal, no
//!    control characters, no symlinks).
//! 2. Builds or ingests a [`crash_sim_core::model::Body`] from a procedural 3D lattice,
//!    raw `.bsn` text ([`crash_sim_io::format::parse`]), or an LS-DYNA `.k` keyword deck
//!    ([`crash_sim_io::lsdyna::parse_k_str`] + SI normalization).
//! 3. Runs a canonical `.bsn` export -> parse -> re-export roundtrip via
//!    [`crash_sim_io::format::write`] / [`crash_sim_io::format::parse`], verifying exact
//!    structural equality, byte-for-byte canonical stability, and mass conservation
//!    ([`crash_sim_io::diagnostic::body_total_mass`]).
//! 4. Runs [`crash_sim_core::Sim::from_body`] twice — once on the original body and once
//!    on the roundtripped body — chaining every node position and velocity into
//!    [`crash_sim_core::statehash::Hasher`], and verifies bit-identical simulation state
//!    hashes, samples, and replay frames.
//! 5. Runs a canonical `rpl 1` replay export -> parse -> re-export roundtrip via
//!    [`crash_sim_io::replay::write_replay`] / [`crash_sim_io::replay::parse_replay`],
//!    verifying exact structural and byte-for-byte fidelity.
//! 6. Exports a v2 trajectory stream via [`crash_sim_io::trajectory::body_text`] from both
//!    original and roundtripped bodies, verifies byte equality and parses/checks the v2
//!    header and coordinate rows.
//! 7. Exports glTF 2.0 replay frames via [`crash_sim_io::gltf_export::export_replay`] from
//!    both original and roundtripped state, verifies byte equality across all frames and
//!    strictly parses the exported glTF 2.0 JSON via [`foundation::json`].
//! 8. Emits canonical verification JSON and SHA-256 manifest JSON, stages all artifacts
//!    and dependency edges in a cloned [`AssetDb`], writes all files atomically into
//!    `out_dir/<name>/` without following symlinks, and only commits `db` once every file
//!    is safely in place.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use crash_sim_core::model::{
    Body, BodyBeam, Group, Material, Node, Plane as BodyPlane, SpotWeld, Velocity,
};
use crash_sim_core::statehash::Hasher as StateHasher;
use crash_sim_core::{BreakEvent, Config, Sample, Sim, Vec3};
use crash_sim_io::diagnostic::body_total_mass;
use crash_sim_io::format;
use crash_sim_io::gltf_export::{self, GltfReplay};
use crash_sim_io::lsdyna::{self, AxisConvention, UnitSystem};
use crash_sim_io::replay::{self, Replay};
use crash_sim_io::trajectory;
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};

/// AssetDb URI prefix for every artifact emitted by this bridge.
pub const URI_PREFIX: &str = "physics://crash_io";
/// Canonical schema identifier for `<name>_verification.json`.
pub const VERIFICATION_SCHEMA: &str = "forge.crash_io.verification.v1";
/// Canonical schema identifier for `<name>_manifest.json`.
pub const MANIFEST_SCHEMA: &str = "forge.crash_io.manifest.v1";
/// Provenance tool name stored in metadata and JSON reports.
pub const BRIDGE_TOOL_NAME: &str = "desktop-studio.crash_io_bridge";
/// Provenance tool version stored in metadata and JSON reports.
pub const BRIDGE_TOOL_VERSION: &str = "1.0.0";

/// Artifact roles in publication order.
pub const ROLES: [&str; 6] = [
    "body_bsn",
    "replay_rpl",
    "trajectory_csv",
    "gltf_mesh",
    "verification",
    "manifest",
];

/// Maximum length of a bridge run name in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Maximum byte length of inline `.bsn` or LS-DYNA `.k` source text.
pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of nodes supported by a bridge run.
pub const MAX_NODES: usize = 256;
/// Accepted lattice bay count along each axis (`bays_x`, `bays_y`, `bays_z`).
pub const LATTICE_BAYS_RANGE: (usize, usize) = (1, 8);
/// Accepted lattice cell edge length in metres.
pub const CELL_SIZE_RANGE_M: (f64, f64) = (0.1, 5.0);
/// Accepted lattice elevation above ground (`y = 0`) in metres.
pub const ORIGIN_Y_RANGE_M: (f64, f64) = (0.05, 10.0);
/// Accepted per-node mass in kilograms.
pub const NODE_MASS_RANGE_KG: (f64, f64) = (0.5, 500.0);
/// Accepted beam spring stiffness in N/m.
pub const STIFFNESS_RANGE_N_PER_M: (f64, f64) = (100.0, 5.0e6);
/// Accepted beam axial damping in N*s/m.
pub const DAMPING_RANGE_NS_PER_M: (f64, f64) = (0.0, 1.0e5);
/// Accepted plastic yield strain (dimensionless).
pub const YIELD_STRAIN_RANGE: (f64, f64) = (0.01, 0.45);
/// Accepted tensile/compressive break strain (dimensionless).
pub const BREAK_STRAIN_RANGE: (f64, f64) = (0.05, 0.90);
/// Accepted initial forward velocity along +X in m/s.
pub const INITIAL_SPEED_RANGE_MPS: (f64, f64) = (0.0, 40.0);
/// Accepted rigid barrier X-coordinate range in metres.
pub const BARRIER_X_RANGE_M: (f64, f64) = (0.1, 30.0);
/// Accepted output timestep `dt` in seconds.
pub const DT_RANGE_S: (f64, f64) = (1.0e-4, 0.05);
/// Accepted simulation output step count.
pub const STEPS_RANGE: (usize, usize) = (2, 400);
/// Accepted physics substeps per output step.
pub const SUBSTEPS_RANGE: (u32, u32) = (1, 256);
/// Accepted gravity magnitude in m/s^2.
pub const GRAVITY_RANGE_MPS2: (f64, f64) = (0.0, 50.0);
/// Accepted trajectory export frame stride.
pub const TRAJECTORY_STRIDE_RANGE: (u64, u64) = (1, 64);
/// Accepted glTF beam strut radius in metres.
pub const BEAM_RADIUS_RANGE_M: (f64, f64) = (1.0e-3, 0.5);

const DEFAULT_LSDYNA_NODE_MASS_KG: f64 = 10.0;
const DEFAULT_LSDYNA_STIFFNESS_N_PER_M: f64 = 20_000.0;
const DEFAULT_LSDYNA_DAMPING_NS_PER_M: f64 = 80.0;
const MIN_LSDYNA_BEAM_REST_M: f64 = 1.0e-6;
const STRICT_JSON_MAX_BYTES: usize = 32 * 1024 * 1024;
const STRICT_JSON_MAX_DEPTH: usize = 64;

// ------------------------------------------------------------------ errors

/// Failure of a Crash-Sim IO bridge run.
///
/// On error, no partial artifacts are committed to disk and the caller's
/// [`AssetDb`] is left unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrashIoBridgeError {
    /// Run name is empty, too long, reserved, or not path-safe.
    InvalidName(String),
    /// A spec field is non-finite, out of bounds, or inconsistent.
    InvalidSpec(String),
    /// Output directory path is empty, non-UTF-8, contains control chars, or `..`.
    InvalidPath(String),
    /// `.bsn` parsing failed.
    FormatParse(String),
    /// LS-DYNA `.k` parsing or SI normalization failed.
    LsDynaParse(String),
    /// `crash_sim_core::Sim` rejected the body/config or aborted during stepping.
    Simulation(String),
    /// `replay`, `trajectory`, or `gltf_export` serialization/validation failed.
    Export(String),
    /// Export -> parse roundtrip failed structural, byte, or simulation fidelity.
    RoundtripMismatch(String),
    /// Filesystem failure (including refused symlinks or non-regular targets).
    Io { path: String, message: String },
    /// Staging or verifying records in [`AssetDb`] failed.
    AssetDb(String),
}

impl fmt::Display for CrashIoBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(m) => write!(f, "invalid crash IO bridge name: {m}"),
            Self::InvalidSpec(m) => write!(f, "invalid crash IO bridge spec: {m}"),
            Self::InvalidPath(m) => write!(f, "invalid output path: {m}"),
            Self::FormatParse(m) => write!(f, "BSN format parse failed: {m}"),
            Self::LsDynaParse(m) => write!(f, "LS-DYNA deck parse failed: {m}"),
            Self::Simulation(m) => write!(f, "crash simulation failed: {m}"),
            Self::Export(m) => write!(f, "crash IO export failed: {m}"),
            Self::RoundtripMismatch(m) => write!(f, "roundtrip fidelity mismatch: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "AssetDb publish failed: {m}"),
        }
    }
}

impl std::error::Error for CrashIoBridgeError {}

type BridgeResult<T> = Result<T, CrashIoBridgeError>;

fn invalid_spec(msg: impl Into<String>) -> CrashIoBridgeError {
    CrashIoBridgeError::InvalidSpec(msg.into())
}

// -------------------------------------------------------------------- spec

/// Procedural 3D crashable lattice specification built into a [`Body`].
#[derive(Debug, Clone, PartialEq)]
pub struct LatticeBodySpec {
    /// Number of bays along +X (`1..=8`).
    pub bays_x: usize,
    /// Number of bays along +Y (`1..=8`).
    pub bays_y: usize,
    /// Number of bays along +Z (`1..=8`).
    pub bays_z: usize,
    /// Uniform edge length of each lattice cell in metres.
    pub cell_size_m: f64,
    /// Lowest node Y elevation above the ground plane (`y = 0`) in metres.
    pub origin_y_m: f64,
    /// Mass assigned to each node in kilograms.
    pub node_mass_kg: f64,
    /// Axial stiffness of lattice beams in N/m.
    pub stiffness_n_per_m: f64,
    /// Axial damping of lattice beams in N*s/m.
    pub damping_ns_per_m: f64,
    /// Optional plastic yield strain (dimensionless).
    pub yield_strain: Option<f64>,
    /// Optional tensile/compressive break strain (dimensionless, must exceed `yield_strain`).
    pub break_strain: Option<f64>,
    /// Initial velocity along +X for all lattice nodes in m/s.
    pub initial_velocity_x_mps: f64,
    /// Optional rigid barrier plane at `x = barrier_x_m` facing `-X`.
    pub barrier_x_m: Option<f64>,
    /// When true, attaches a version-4 [`SpotWeld`] across the leading face.
    pub include_spot_weld: bool,
}

impl LatticeBodySpec {
    /// A compact 2x1x1 crushable lattice with yield strain, a spot weld (`bsn 4`), and a
    /// frontal rigid barrier plane.
    pub fn demo() -> Self {
        Self {
            bays_x: 2,
            bays_y: 1,
            bays_z: 1,
            cell_size_m: 0.5,
            origin_y_m: 0.4,
            node_mass_kg: 12.0,
            stiffness_n_per_m: 25_000.0,
            damping_ns_per_m: 120.0,
            yield_strain: Some(0.08),
            break_strain: Some(0.35),
            initial_velocity_x_mps: 8.0,
            barrier_x_m: Some(1.06),
            include_spot_weld: true,
        }
    }

    /// Total number of nodes `(bays_x + 1) * (bays_y + 1) * (bays_z + 1)`, if no overflow.
    pub fn node_count(&self) -> Option<usize> {
        let nx = self.bays_x.checked_add(1)?;
        let ny = self.bays_y.checked_add(1)?;
        let nz = self.bays_z.checked_add(1)?;
        nx.checked_mul(ny)?.checked_mul(nz)
    }

    /// Fail-closed validation of lattice dimensions and material parameters.
    pub fn validate(&self) -> BridgeResult<()> {
        check_usize_range("bays_x", self.bays_x, LATTICE_BAYS_RANGE)?;
        check_usize_range("bays_y", self.bays_y, LATTICE_BAYS_RANGE)?;
        check_usize_range("bays_z", self.bays_z, LATTICE_BAYS_RANGE)?;
        let nodes = self
            .node_count()
            .ok_or_else(|| invalid_spec("lattice node count overflow"))?;
        if nodes > MAX_NODES {
            return Err(invalid_spec(format!(
                "lattice produces {nodes} nodes, exceeding maximum {MAX_NODES}"
            )));
        }
        check_f64_range("cell_size_m", self.cell_size_m, CELL_SIZE_RANGE_M)?;
        check_f64_range("origin_y_m", self.origin_y_m, ORIGIN_Y_RANGE_M)?;
        check_f64_range("node_mass_kg", self.node_mass_kg, NODE_MASS_RANGE_KG)?;
        check_f64_range(
            "stiffness_n_per_m",
            self.stiffness_n_per_m,
            STIFFNESS_RANGE_N_PER_M,
        )?;
        check_f64_range(
            "damping_ns_per_m",
            self.damping_ns_per_m,
            DAMPING_RANGE_NS_PER_M,
        )?;
        if let Some(y) = self.yield_strain {
            check_f64_range("yield_strain", y, YIELD_STRAIN_RANGE)?;
        }
        if let Some(b) = self.break_strain {
            check_f64_range("break_strain", b, BREAK_STRAIN_RANGE)?;
        }
        if let (Some(y), Some(b)) = (self.yield_strain, self.break_strain)
            && b <= y
        {
            return Err(invalid_spec(format!(
                "break_strain ({b}) must be strictly greater than yield_strain ({y})"
            )));
        }
        check_f64_range(
            "initial_velocity_x_mps",
            self.initial_velocity_x_mps,
            INITIAL_SPEED_RANGE_MPS,
        )?;
        if let Some(bx) = self.barrier_x_m {
            check_f64_range("barrier_x_m", bx, BARRIER_X_RANGE_M)?;
            let front_x = self.bays_x as f64 * self.cell_size_m;
            if bx <= front_x + 1.0e-3 {
                return Err(invalid_spec(format!(
                    "barrier_x_m ({bx}) must sit beyond the lattice front x ({front_x})"
                )));
            }
        }
        Ok(())
    }
}

/// Source used to construct the initial [`crash_sim_core::model::Body`].
#[derive(Debug, Clone, PartialEq)]
pub enum CrashBodySource {
    /// Build a deterministic 3D lattice [`Body`] directly from parameters.
    ProceduralLattice(LatticeBodySpec),
    /// Parse an existing `.bsn` text payload via [`crash_sim_io::format::parse`].
    BsnText(String),
    /// Parse an LS-DYNA `.k` keyword deck via [`crash_sim_io::lsdyna::parse_k_str`] and
    /// normalize it into a [`Body`].
    LsDynaDeck(String),
}

impl CrashBodySource {
    /// Stable identifier recorded in verification/manifest JSON and AssetDb metadata.
    pub fn kind_id(&self) -> &'static str {
        match self {
            Self::ProceduralLattice(_) => "procedural_lattice",
            Self::BsnText(_) => "bsn_text",
            Self::LsDynaDeck(_) => "lsdyna_deck",
        }
    }
}

/// Input specification for [`run_crash_io_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct CrashIoBridgeSpec {
    /// Path-safe run name; artifacts are emitted under `out_dir/<name>/`.
    pub name: String,
    /// How the initial crash body is constructed or ingested.
    pub source: CrashBodySource,
    /// Output step in seconds.
    pub dt_s: f64,
    /// Number of output steps after `t = 0`.
    pub steps: usize,
    /// Physics substeps per output step.
    pub substeps: u32,
    /// Gravitational acceleration magnitude in m/s^2 (`0.0` for sled tests).
    pub gravity_mps2: f64,
    /// Output frame stride for the v2 trajectory stream.
    pub trajectory_stride: u64,
    /// Force beam-strut geometry instead of outer lattice skin in glTF export.
    pub force_beams_gltf: bool,
    /// Strut radius in metres when glTF exports beam geometry.
    pub beam_radius_m: f64,
}

impl CrashIoBridgeSpec {
    /// Fast, deterministic default demo run: 2x1x1 crushable `bsn 4` lattice hitting a
    /// rigid barrier wall over 25 output steps (`50 ms` at `500 Hz`).
    pub fn demo(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source: CrashBodySource::ProceduralLattice(LatticeBodySpec::demo()),
            dt_s: 0.002,
            steps: 25,
            substeps: 16,
            gravity_mps2: 0.0,
            trajectory_stride: 1,
            force_beams_gltf: false,
            beam_radius_m: gltf_export::DEFAULT_BEAM_RADIUS,
        }
    }

    /// Creates a spec that ingests and roundtrips an inline `.bsn` text payload.
    pub fn from_bsn(name: impl Into<String>, bsn_text: impl Into<String>) -> Self {
        Self {
            source: CrashBodySource::BsnText(bsn_text.into()),
            ..Self::demo(name)
        }
    }

    /// Creates a spec that ingests an inline LS-DYNA `.k` keyword deck, converts it into
    /// a [`Body`], simulates it, and verifies the full IO roundtrip.
    pub fn from_lsdyna(name: impl Into<String>, deck_text: impl Into<String>) -> Self {
        Self {
            source: CrashBodySource::LsDynaDeck(deck_text.into()),
            ..Self::demo(name)
        }
    }

    /// Simulated duration in seconds (`steps * dt_s`).
    pub fn duration_s(&self) -> f64 {
        self.steps as f64 * self.dt_s
    }

    /// Fail-closed validation of every spec field before any parsing, simulation, or I/O.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_name(&self.name)?;
        check_f64_range("dt_s", self.dt_s, DT_RANGE_S)?;
        check_usize_range("steps", self.steps, STEPS_RANGE)?;
        if !(SUBSTEPS_RANGE.0..=SUBSTEPS_RANGE.1).contains(&self.substeps) {
            return Err(invalid_spec(format!(
                "substeps {} out of range {}..={}",
                self.substeps, SUBSTEPS_RANGE.0, SUBSTEPS_RANGE.1
            )));
        }
        check_f64_range("gravity_mps2", self.gravity_mps2, GRAVITY_RANGE_MPS2)?;
        if !(TRAJECTORY_STRIDE_RANGE.0..=TRAJECTORY_STRIDE_RANGE.1)
            .contains(&self.trajectory_stride)
        {
            return Err(invalid_spec(format!(
                "trajectory_stride {} out of range {}..={}",
                self.trajectory_stride, TRAJECTORY_STRIDE_RANGE.0, TRAJECTORY_STRIDE_RANGE.1
            )));
        }
        check_f64_range("beam_radius_m", self.beam_radius_m, BEAM_RADIUS_RANGE_M)?;
        let duration = self.duration_s();
        if !duration.is_finite() || duration <= 0.0 {
            return Err(invalid_spec(format!(
                "computed duration {duration} must be finite and > 0"
            )));
        }
        match &self.source {
            CrashBodySource::ProceduralLattice(lat) => lat.validate()?,
            CrashBodySource::BsnText(text) => validate_inline_text("bsn_text", text)?,
            CrashBodySource::LsDynaDeck(text) => validate_inline_text("lsdyna_deck", text)?,
        }
        Ok(())
    }
}

fn validate_inline_text(label: &str, text: &str) -> BridgeResult<()> {
    if text.trim().is_empty() {
        return Err(invalid_spec(format!("{label} must not be empty")));
    }
    if text.len() > MAX_INPUT_BYTES {
        return Err(invalid_spec(format!(
            "{label} size {} bytes exceeds maximum {MAX_INPUT_BYTES}",
            text.len()
        )));
    }
    if text.as_bytes().contains(&0) {
        return Err(invalid_spec(format!("{label} must not contain NUL bytes")));
    }
    Ok(())
}

fn check_f64_range(name: &str, value: f64, range: (f64, f64)) -> BridgeResult<()> {
    if !value.is_finite() {
        return Err(invalid_spec(format!("{name} must be finite (got {value})")));
    }
    if value < range.0 || value > range.1 {
        return Err(invalid_spec(format!(
            "{name} {value} out of range {}..={}",
            range.0, range.1
        )));
    }
    Ok(())
}

fn check_usize_range(name: &str, value: usize, range: (usize, usize)) -> BridgeResult<()> {
    if value < range.0 || value > range.1 {
        return Err(invalid_spec(format!(
            "{name} {value} out of range {}..={}",
            range.0, range.1
        )));
    }
    Ok(())
}

/// Validates a portable, path-safe bridge run name.
pub fn validate_name(name: &str) -> BridgeResult<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(CrashIoBridgeError::InvalidName(format!(
            "name must be 1..={MAX_NAME_LEN} bytes"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(CrashIoBridgeError::InvalidName(format!(
            "name {name:?} may only contain ASCII letters, digits, '_' and '-'"
        )));
    }
    if name.starts_with('-') {
        return Err(CrashIoBridgeError::InvalidName(format!(
            "name {name:?} must not start with '-'"
        )));
    }
    if is_windows_reserved_name(name) {
        return Err(CrashIoBridgeError::InvalidName(format!(
            "name {name:?} is a reserved Windows device name"
        )));
    }
    Ok(())
}

fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix)
            && rest.len() == 1
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

/// Canonical `AssetDb` URI prefix for a run name.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

/// Canonical artifact file names in [`ROLES`] order.
pub fn artifact_file_names(name: &str) -> [String; 6] {
    [
        format!("{name}.bsn"),
        format!("{name}.rpl"),
        format!("{name}_trajectory.csv"),
        format!("{name}_deformed.gltf"),
        format!("{name}_verification.json"),
        format!("{name}_manifest.json"),
    ]
}

// ------------------------------------------------------------------ report

/// One artifact written to disk and registered in [`AssetDb`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashIoArtifact {
    /// Logical role from [`ROLES`].
    pub role: &'static str,
    /// File basename inside `out_dir/<name>/`.
    pub file: String,
    /// Canonical `AssetDb` URI.
    pub uri: String,
    /// Path on disk.
    pub path: PathBuf,
    /// Assigned [`AssetId`] in [`AssetDb`].
    pub asset_id: AssetId,
    /// Registered [`AssetKind`].
    pub kind: AssetKind,
    /// Lowercase SHA-256 hex digest of the artifact bytes.
    pub sha256: String,
    /// Byte length of the artifact payload.
    pub byte_len: usize,
}

/// Detailed roundtrip verification findings emitted into `<name>_verification.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct RoundtripFidelity {
    /// BSN format version header (`1..=4`).
    pub bsn_version: u32,
    /// `format::parse(format::write(&body)) == body`.
    pub bsn_structural_exact: bool,
    /// `format::write(&reparsed) == format::write(&body)`.
    pub bsn_canonical_byte_exact: bool,
    /// Total body mass before BSN export (kg).
    pub total_mass_before_kg: f64,
    /// Total body mass after BSN parse (kg).
    pub total_mass_after_kg: f64,
    /// Bit-exact simulation state hash (FNV-1a 64 hex) on original body.
    pub sim_state_hash_original: String,
    /// Bit-exact simulation state hash (FNV-1a 64 hex) on reparsed body.
    pub sim_state_hash_reparsed: String,
    /// Both simulations matched bit-for-bit on state hash, samples, and replay frames.
    pub sim_roundtrip_bit_exact: bool,
    /// `replay::parse_replay(replay::write_replay(&r)) == r`.
    pub replay_structural_exact: bool,
    /// `replay::write_replay(&reparsed_r) == replay::write_replay(&r)`.
    pub replay_canonical_byte_exact: bool,
    /// Position-only FNV-1a 64 state hash across all replay frames.
    pub replay_positions_hash: String,
    /// `trajectory::body_text` matched byte-for-byte between original and reparsed body.
    pub trajectory_byte_exact: bool,
    /// Number of sampled frames verified in the trajectory v2 stream.
    pub trajectory_frames_verified: usize,
    /// Number of coordinate rows verified in the trajectory v2 stream.
    pub trajectory_rows_verified: usize,
    /// `gltf_export::export_replay` matched byte-for-byte across manifest and every frame.
    pub gltf_byte_exact: bool,
    /// glTF geometry structure chosen (`skin`, `cube`, or `beams`).
    pub gltf_structure: String,
    /// Number of glTF 2.0 frames exported and verified.
    pub gltf_frame_count: usize,
    /// Summary line produced by [`crash_sim_io::gltf_export::summary`].
    pub gltf_summary: String,
}

/// Completed Crash-Sim IO bridge report returned by [`run_crash_io_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct CrashIoBridgeReport {
    /// Run name.
    pub name: String,
    /// Source kind identifier (`procedural_lattice`, `bsn_text`, or `lsdyna_deck`).
    pub source_kind: &'static str,
    /// Job directory on disk (`out_dir/<name>`).
    pub out_dir: PathBuf,
    /// Node count of the verified [`Body`].
    pub node_count: usize,
    /// Beam count of the verified [`Body`].
    pub beam_count: usize,
    /// Spot-weld count of the verified [`Body`].
    pub weld_count: usize,
    /// Collider plane count (excluding default ground) of the verified [`Body`].
    pub plane_count: usize,
    /// Number of simulation samples recorded (`steps + 1`, including `t = 0`).
    pub sample_count: usize,
    /// First barrier/ground contact time reported by [`Sim`], if any.
    pub first_contact_s: Option<f64>,
    /// Peak axial beam strain observed across all samples.
    pub max_beam_strain: f64,
    /// Total number of broken beams recorded during the run.
    pub broken_beams: usize,
    /// Optional LS-DYNA deck SHA-256 digest when source is [`CrashBodySource::LsDynaDeck`].
    pub lsdyna_source_sha256: Option<String>,
    /// Roundtrip verification summary.
    pub fidelity: RoundtripFidelity,
    /// Canonical `.bsn` text emitted.
    pub bsn_text: String,
    /// Canonical `.rpl` text emitted.
    pub replay_text: String,
    /// Canonical v2 trajectory CSV text emitted.
    pub trajectory_text: String,
    /// Final deformed glTF 2.0 frame JSON emitted.
    pub deformed_gltf_json: String,
    /// Canonical verification JSON emitted.
    pub verification_json: String,
    /// Canonical SHA-256 manifest JSON emitted.
    pub manifest_json: String,
    /// All artifacts published to disk and [`AssetDb`], in [`ROLES`] order.
    pub artifacts: Vec<CrashIoArtifact>,
}

impl CrashIoBridgeReport {
    /// Looks up a published artifact by its role name from [`ROLES`].
    pub fn artifact(&self, role: &str) -> Option<&CrashIoArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

// ------------------------------------------------------------ body building

#[inline]
fn norm_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn build_procedural_lattice(lat: &LatticeBodySpec) -> Body {
    let nx = lat.bays_x + 1;
    let ny = lat.bays_y + 1;
    let nz = lat.bays_z + 1;
    let node_id = |ix: usize, iy: usize, iz: usize| -> u32 { ((ix * ny + iy) * nz + iz) as u32 };

    let mut nodes = Vec::with_capacity(nx * ny * nz);
    let mut node_ids = Vec::with_capacity(nx * ny * nz);
    let z_half = 0.5 * (lat.bays_z as f64) * lat.cell_size_m;

    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                let id = node_id(ix, iy, iz);
                let pos = Vec3::new(
                    norm_zero(ix as f64 * lat.cell_size_m),
                    norm_zero(lat.origin_y_m + iy as f64 * lat.cell_size_m),
                    norm_zero(iz as f64 * lat.cell_size_m - z_half),
                );
                nodes.push(Node {
                    id,
                    pos,
                    mass: lat.node_mass_kg,
                });
                node_ids.push(id);
            }
        }
    }

    let pos_by_id: BTreeMap<u32, Vec3> = nodes.iter().map(|n| (n.id, n.pos)).collect();
    let mut beam_set = BTreeSet::new();
    let mut beams = Vec::new();
    let mut push_beam = |a: u32, b: u32, mat: &str| {
        let key = (a.min(b), a.max(b));
        if beam_set.insert(key) {
            let rest = (pos_by_id[&key.1] - pos_by_id[&key.0]).length();
            beams.push(BodyBeam {
                a: key.0,
                b: key.1,
                material: mat.to_string(),
                rest,
            });
        }
    };

    // Orthogonal structural edges + face diagonals per cell for shear stability.
    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                let a = node_id(ix, iy, iz);
                if ix + 1 < nx {
                    push_beam(a, node_id(ix + 1, iy, iz), "rail");
                }
                if iy + 1 < ny {
                    push_beam(a, node_id(ix, iy + 1, iz), "rail");
                }
                if iz + 1 < nz {
                    push_beam(a, node_id(ix, iy, iz + 1), "rail");
                }
                if ix + 1 < nx && iy + 1 < ny {
                    push_beam(a, node_id(ix + 1, iy + 1, iz), "brace");
                    push_beam(node_id(ix + 1, iy, iz), node_id(ix, iy + 1, iz), "brace");
                }
                if ix + 1 < nx && iz + 1 < nz {
                    push_beam(a, node_id(ix + 1, iy, iz + 1), "brace");
                    push_beam(node_id(ix + 1, iy, iz), node_id(ix, iy, iz + 1), "brace");
                }
                if iy + 1 < ny && iz + 1 < nz {
                    push_beam(a, node_id(ix, iy + 1, iz + 1), "brace");
                    push_beam(node_id(ix, iy + 1, iz), node_id(ix, iy, iz + 1), "brace");
                }
            }
        }
    }

    let materials = vec![
        Material {
            name: "rail".to_string(),
            stiffness: lat.stiffness_n_per_m,
            damping: lat.damping_ns_per_m,
            yield_strain: lat.yield_strain,
            break_strain: lat.break_strain,
            unload_return: None,
            fail_force: None,
        },
        Material {
            name: "brace".to_string(),
            stiffness: lat.stiffness_n_per_m * 0.5,
            damping: lat.damping_ns_per_m * 0.5,
            yield_strain: lat.yield_strain,
            break_strain: lat.break_strain,
            unload_return: None,
            fail_force: None,
        },
    ];

    let mut welds = Vec::new();
    if lat.include_spot_weld {
        let a = node_id(lat.bays_x, 0, 0);
        let b = node_id(lat.bays_x, lat.bays_y, lat.bays_z);
        if a != b {
            welds.push(SpotWeld {
                a: a.min(b),
                b: a.max(b),
                strength: 40_000.0,
                stiffness: (lat.stiffness_n_per_m * 0.25).max(STIFFNESS_RANGE_N_PER_M.0),
                damping: lat.damping_ns_per_m * 0.25,
            });
        }
    }

    let groups = vec![Group {
        name: "chassis".to_string(),
        nodes: node_ids,
    }];
    let velocities = if lat.initial_velocity_x_mps > 0.0 {
        vec![Velocity {
            group: "chassis".to_string(),
            velocity: Vec3::new(lat.initial_velocity_x_mps, 0.0, 0.0),
        }]
    } else {
        Vec::new()
    };
    let planes = match lat.barrier_x_m {
        Some(bx) => vec![BodyPlane {
            point: Vec3::new(bx, 0.0, 0.0),
            normal: Vec3::new(-1.0, 0.0, 0.0),
        }],
        None => Vec::new(),
    };

    Body {
        materials,
        solids: Vec::new(),
        nodes,
        beams,
        tets: Vec::new(),
        welds,
        cuts: Vec::new(),
        seams: Vec::new(),
        voronoi: None,
        groups,
        velocities,
        wheels: Vec::new(),
        suspensions: Vec::new(),
        tyres: Vec::new(),
        controls: None,
        planes,
    }
}

fn build_body_from_lsdyna(text: &str) -> BridgeResult<(Body, String)> {
    let raw_deck =
        lsdyna::parse_k_str(text).map_err(|e| CrashIoBridgeError::LsDynaParse(e.to_string()))?;
    let source_sha = raw_deck.sha256_hex.clone();
    let norm = raw_deck
        .normalize_to_si(
            UnitSystem::SiMetersKgSec,
            AxisConvention::CrashSimForwardXUpY,
        )
        .map_err(|e| CrashIoBridgeError::LsDynaParse(e.to_string()))?;

    if norm.nodes.len() < 2 {
        return Err(CrashIoBridgeError::LsDynaParse(format!(
            "LS-DYNA deck needs at least 2 nodes, found {}",
            norm.nodes.len()
        )));
    }
    if norm.nodes.len() > MAX_NODES {
        return Err(CrashIoBridgeError::LsDynaParse(format!(
            "LS-DYNA deck has {} nodes, exceeding maximum {MAX_NODES}",
            norm.nodes.len()
        )));
    }

    let mut mass_by_nid: BTreeMap<i64, f64> = BTreeMap::new();
    for me in &norm.mass_elements {
        if !me.mass.is_finite() || me.mass <= 0.0 {
            return Err(CrashIoBridgeError::LsDynaParse(format!(
                "invalid mass element {} on node {}: {}",
                me.eid, me.nid, me.mass
            )));
        }
        *mass_by_nid.entry(me.nid).or_insert(0.0) += me.mass;
    }

    let mut nid_to_id: BTreeMap<i64, u32> = BTreeMap::new();
    let mut nodes = Vec::with_capacity(norm.nodes.len());
    let mut pos_by_id: BTreeMap<u32, Vec3> = BTreeMap::new();
    let mut min_y = f64::INFINITY;

    for (idx, n) in norm.nodes.iter().enumerate() {
        let [x, y, z] = n.pos;
        if !(x.is_finite() && y.is_finite() && z.is_finite()) {
            return Err(CrashIoBridgeError::LsDynaParse(format!(
                "LS-DYNA node {} has non-finite coordinates",
                n.nid
            )));
        }
        let id = idx as u32;
        if nid_to_id.insert(n.nid, id).is_some() {
            return Err(CrashIoBridgeError::LsDynaParse(format!(
                "duplicate LS-DYNA node id {}",
                n.nid
            )));
        }
        let mass = mass_by_nid
            .get(&n.nid)
            .copied()
            .unwrap_or(DEFAULT_LSDYNA_NODE_MASS_KG);
        check_f64_range("lsdyna node mass", mass, NODE_MASS_RANGE_KG)
            .map_err(|e| CrashIoBridgeError::LsDynaParse(e.to_string()))?;
        min_y = min_y.min(y);
        let pos = Vec3::new(norm_zero(x), norm_zero(y), norm_zero(z));
        pos_by_id.insert(id, pos);
        nodes.push(Node { id, pos, mass });
    }

    // Shift body upward if any node starts below y = 0 so it sits cleanly above the ground plane.
    if min_y < 0.05 {
        let lift = 0.05 - min_y;
        for node in &mut nodes {
            node.pos.y = norm_zero(node.pos.y + lift);
            pos_by_id.insert(node.id, node.pos);
        }
    }

    let mut edges: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut add_edge = |n1: i64, n2: i64| -> BridgeResult<()> {
        let a = *nid_to_id.get(&n1).ok_or_else(|| {
            CrashIoBridgeError::LsDynaParse(format!("edge references unknown node {n1}"))
        })?;
        let b = *nid_to_id.get(&n2).ok_or_else(|| {
            CrashIoBridgeError::LsDynaParse(format!("edge references unknown node {n2}"))
        })?;
        if a == b {
            return Err(CrashIoBridgeError::LsDynaParse(format!(
                "degenerate self-loop edge on node {n1}"
            )));
        }
        edges.insert((a.min(b), a.max(b)));
        Ok(())
    };

    for bm in &norm.beams {
        add_edge(bm.n1, bm.n2)?;
    }
    for sh in &norm.shells {
        let count = if sh.is_tri { 3 } else { 4 };
        for i in 0..count {
            let next = (i + 1) % count;
            add_edge(sh.nodes[i], sh.nodes[next])?;
        }
    }

    if edges.is_empty() {
        return Err(CrashIoBridgeError::LsDynaParse(
            "LS-DYNA deck contains no beam or shell edges".to_string(),
        ));
    }

    let mut beams = Vec::with_capacity(edges.len());
    for (a, b) in edges {
        let rest = (pos_by_id[&b] - pos_by_id[&a]).length();
        if !rest.is_finite() || rest < MIN_LSDYNA_BEAM_REST_M {
            return Err(CrashIoBridgeError::LsDynaParse(format!(
                "LS-DYNA edge ({a}, {b}) has degenerate length {rest}"
            )));
        }
        beams.push(BodyBeam {
            a,
            b,
            material: "dyna_steel".to_string(),
            rest,
        });
    }

    let stiffness = norm
        .materials
        .first()
        .map(|m| {
            let e = m.e();
            if e.is_finite() && e > 0.0 {
                (e * 1.0e-7).clamp(STIFFNESS_RANGE_N_PER_M.0, 200_000.0)
            } else {
                DEFAULT_LSDYNA_STIFFNESS_N_PER_M
            }
        })
        .unwrap_or(DEFAULT_LSDYNA_STIFFNESS_N_PER_M);

    let materials = vec![Material {
        name: "dyna_steel".to_string(),
        stiffness,
        damping: DEFAULT_LSDYNA_DAMPING_NS_PER_M,
        yield_strain: None,
        break_strain: None,
        unload_return: None,
        fail_force: None,
    }];

    let mut welds = Vec::new();
    for sw in &norm.spotwelds {
        let a = *nid_to_id.get(&sw.n1).ok_or_else(|| {
            CrashIoBridgeError::LsDynaParse(format!("spotweld references unknown node {}", sw.n1))
        })?;
        let b = *nid_to_id.get(&sw.n2).ok_or_else(|| {
            CrashIoBridgeError::LsDynaParse(format!("spotweld references unknown node {}", sw.n2))
        })?;
        if a != b {
            let strength = if sw.sn.is_finite() && sw.sn > 0.0 {
                sw.sn
            } else {
                25_000.0
            };
            welds.push(SpotWeld {
                a: a.min(b),
                b: a.max(b),
                strength,
                stiffness: (stiffness * 0.25).max(STIFFNESS_RANGE_N_PER_M.0),
                damping: DEFAULT_LSDYNA_DAMPING_NS_PER_M * 0.25,
            });
        }
    }

    let all_ids: Vec<u32> = nodes.iter().map(|n| n.id).collect();
    let mut groups = Vec::new();
    let mut velocities = Vec::new();
    if let Some(iv) = norm.initial_velocities.first() {
        let [vx, vy, vz] = iv.v;
        if !(vx.is_finite() && vy.is_finite() && vz.is_finite()) {
            return Err(CrashIoBridgeError::LsDynaParse(
                "LS-DYNA initial velocity is not finite".to_string(),
            ));
        }
        let speed = (vx * vx + vy * vy + vz * vz).sqrt();
        if speed > INITIAL_SPEED_RANGE_MPS.1 {
            return Err(CrashIoBridgeError::LsDynaParse(format!(
                "LS-DYNA initial speed {speed:.3} m/s exceeds maximum {}",
                INITIAL_SPEED_RANGE_MPS.1
            )));
        }
        groups.push(Group {
            name: "chassis".to_string(),
            nodes: all_ids,
        });
        velocities.push(Velocity {
            group: "chassis".to_string(),
            velocity: Vec3::new(norm_zero(vx), norm_zero(vy), norm_zero(vz)),
        });
    }

    let body = Body {
        materials,
        solids: Vec::new(),
        nodes,
        beams,
        tets: Vec::new(),
        welds,
        cuts: Vec::new(),
        seams: Vec::new(),
        voronoi: None,
        groups,
        velocities,
        wheels: Vec::new(),
        suspensions: Vec::new(),
        tyres: Vec::new(),
        controls: None,
        planes: Vec::new(),
    };
    Ok((body, source_sha))
}

fn load_initial_body(source: &CrashBodySource) -> BridgeResult<(Body, Option<String>)> {
    match source {
        CrashBodySource::ProceduralLattice(lat) => Ok((build_procedural_lattice(lat), None)),
        CrashBodySource::BsnText(text) => {
            let body =
                format::parse(text).map_err(|e| CrashIoBridgeError::FormatParse(e.to_string()))?;
            if body.nodes.len() > MAX_NODES {
                return Err(CrashIoBridgeError::InvalidSpec(format!(
                    "BSN body has {} nodes, exceeding maximum {MAX_NODES}",
                    body.nodes.len()
                )));
            }
            Ok((body, None))
        }
        CrashBodySource::LsDynaDeck(text) => {
            let (body, sha) = build_body_from_lsdyna(text)?;
            Ok((body, Some(sha)))
        }
    }
}

// -------------------------------------------------------------- simulation

struct SimRunResult {
    replay: Replay,
    samples: Vec<Sample>,
    first_contact_s: Option<f64>,
    breaks: Vec<BreakEvent>,
    state_hash_hex: String,
    positions_hash_hex: String,
}

fn hash_positions(replay: &Replay) -> BridgeResult<String> {
    let mut hasher = StateHasher::new();
    hasher.write_u64(replay.frames.len() as u64);
    hasher
        .write_f64(replay.dt)
        .map_err(|e| CrashIoBridgeError::Simulation(e.to_string()))?;
    for (frame_idx, frame) in replay.frames.iter().enumerate() {
        hasher.write_u64(frame_idx as u64);
        for p in frame {
            hasher
                .write_slice_f64(&[p.x, p.y, p.z])
                .map_err(|e| CrashIoBridgeError::Simulation(e.to_string()))?;
        }
    }
    Ok(hasher.hex())
}

fn execute_sim(cfg: &Config, body: &Body) -> BridgeResult<SimRunResult> {
    let mut sim = Sim::from_body(cfg.clone(), body).map_err(CrashIoBridgeError::Simulation)?;
    let steps = crash_sim_core::step_count(cfg);
    let mut rpl = Replay::new(cfg.dt).map_err(CrashIoBridgeError::Export)?;
    let mut samples = Vec::with_capacity(steps as usize + 1);
    let mut hasher = StateHasher::new();

    let record_step = |step: u64,
                       sim: &Sim,
                       rpl: &mut Replay,
                       samples: &mut Vec<Sample>,
                       hasher: &mut StateHasher|
     -> BridgeResult<()> {
        rpl.push(&sim.pos).map_err(CrashIoBridgeError::Export)?;
        samples.push(sim.sample());
        hasher.write_u64(step);
        for p in &sim.pos {
            hasher
                .write_slice_f64(&[p.x, p.y, p.z])
                .map_err(|e| CrashIoBridgeError::Simulation(e.to_string()))?;
        }
        for v in &sim.vel {
            hasher
                .write_slice_f64(&[v.x, v.y, v.z])
                .map_err(|e| CrashIoBridgeError::Simulation(e.to_string()))?;
        }
        Ok(())
    };

    record_step(0, &sim, &mut rpl, &mut samples, &mut hasher)?;
    for step in 1..=steps {
        sim.advance();
        sim.check().map_err(|e| {
            CrashIoBridgeError::Simulation(format!(
                "simulation unstable at step {step} (t={:.4} s): {e}",
                step as f64 * cfg.dt
            ))
        })?;
        record_step(step, &sim, &mut rpl, &mut samples, &mut hasher)?;
    }

    let positions_hash_hex = hash_positions(&rpl)?;
    Ok(SimRunResult {
        replay: rpl,
        samples,
        first_contact_s: sim.first_contact_s,
        breaks: sim.breaks,
        state_hash_hex: hasher.hex(),
        positions_hash_hex,
    })
}

fn samples_bit_equal(a: &[Sample], b: &[Sample]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.t.to_bits() == y.t.to_bits()
                && x.min_y.to_bits() == y.min_y.to_bits()
                && x.center_y.to_bits() == y.center_y.to_bits()
                && x.max_beam_strain.to_bits() == y.max_beam_strain.to_bits()
                && x.broken_beams == y.broken_beams
        })
}

// --------------------------------------------------- format / gltf checks

fn detect_bsn_version(bsn_text: &str) -> BridgeResult<u32> {
    let first = bsn_text
        .lines()
        .next()
        .ok_or_else(|| CrashIoBridgeError::RoundtripMismatch("empty BSN output".into()))?;
    let ver = first
        .strip_prefix("bsn ")
        .ok_or_else(|| {
            CrashIoBridgeError::RoundtripMismatch(format!("unexpected BSN header: {first:?}"))
        })?
        .parse::<u32>()
        .map_err(|_| {
            CrashIoBridgeError::RoundtripMismatch(format!("unparseable BSN header: {first:?}"))
        })?;
    Ok(ver)
}

fn verify_trajectory_v2(
    text: &str,
    expected_nodes: usize,
    expected_beams: usize,
    expected_walls: usize,
    expected_frames: usize,
) -> BridgeResult<(usize, usize)> {
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| CrashIoBridgeError::Export("empty trajectory text".into()))?;
    if header != trajectory::HEADER_V2 {
        return Err(CrashIoBridgeError::Export(format!(
            "expected trajectory header {:?}, got {header:?}",
            trajectory::HEADER_V2
        )));
    }
    let nodes_line = lines
        .next()
        .ok_or_else(|| CrashIoBridgeError::Export("trajectory missing nodes header".into()))?;
    let parsed_nodes: usize = nodes_line
        .strip_prefix("nodes,")
        .ok_or_else(|| {
            CrashIoBridgeError::Export(format!("unexpected nodes header: {nodes_line:?}"))
        })?
        .parse()
        .map_err(|_| CrashIoBridgeError::Export(format!("invalid node count: {nodes_line:?}")))?;
    if parsed_nodes != expected_nodes {
        return Err(CrashIoBridgeError::RoundtripMismatch(format!(
            "trajectory nodes {parsed_nodes} != body nodes {expected_nodes}"
        )));
    }

    let mut beams_seen = 0usize;
    let mut walls_seen = 0usize;
    let mut saw_columns = false;
    let mut rows_seen = 0usize;

    for (idx, line) in lines.enumerate() {
        let line_no = idx + 3;
        if !saw_columns {
            if line == trajectory::COLUMNS {
                saw_columns = true;
            } else if line.starts_with("beam,") {
                beams_seen += 1;
            } else if line.starts_with("wall,") {
                walls_seen += 1;
            } else {
                return Err(CrashIoBridgeError::Export(format!(
                    "trajectory line {line_no}: unexpected header directive {line:?}"
                )));
            }
            continue;
        }
        if line.starts_with("break,") {
            let parts: Vec<&str> = line.split(',').collect();
            if parts.len() != 3 {
                return Err(CrashIoBridgeError::Export(format!(
                    "trajectory line {line_no}: malformed break row {line:?}"
                )));
            }
            let t: f64 = parts[1].parse().map_err(|_| {
                CrashIoBridgeError::Export(format!("trajectory line {line_no}: bad break time"))
            })?;
            let beam_idx: usize = parts[2].parse().map_err(|_| {
                CrashIoBridgeError::Export(format!("trajectory line {line_no}: bad break beam"))
            })?;
            if !t.is_finite() || beam_idx >= expected_beams {
                return Err(CrashIoBridgeError::Export(format!(
                    "trajectory line {line_no}: out-of-range break entry"
                )));
            }
            continue;
        }
        let parts: Vec<&str> = line.split(',').collect();
        if parts.len() != 5 {
            return Err(CrashIoBridgeError::Export(format!(
                "trajectory line {line_no}: expected 5 CSV columns, got {}",
                parts.len()
            )));
        }
        let t: f64 = parts[0].parse().map_err(|_| {
            CrashIoBridgeError::Export(format!("trajectory line {line_no}: bad time"))
        })?;
        let nid: usize = parts[1].parse().map_err(|_| {
            CrashIoBridgeError::Export(format!("trajectory line {line_no}: bad node index"))
        })?;
        let x: f64 = parts[2]
            .parse()
            .map_err(|_| CrashIoBridgeError::Export(format!("trajectory line {line_no}: bad x")))?;
        let y: f64 = parts[3]
            .parse()
            .map_err(|_| CrashIoBridgeError::Export(format!("trajectory line {line_no}: bad y")))?;
        let z: f64 = parts[4]
            .parse()
            .map_err(|_| CrashIoBridgeError::Export(format!("trajectory line {line_no}: bad z")))?;
        if !(t.is_finite() && x.is_finite() && y.is_finite() && z.is_finite())
            || nid >= expected_nodes
        {
            return Err(CrashIoBridgeError::Export(format!(
                "trajectory line {line_no}: non-finite coordinate or invalid node index"
            )));
        }
        rows_seen += 1;
    }

    if !saw_columns {
        return Err(CrashIoBridgeError::Export(
            "trajectory missing columns header".into(),
        ));
    }
    if beams_seen != expected_beams {
        return Err(CrashIoBridgeError::RoundtripMismatch(format!(
            "trajectory beam count {beams_seen} != expected {expected_beams}"
        )));
    }
    if walls_seen != expected_walls {
        return Err(CrashIoBridgeError::RoundtripMismatch(format!(
            "trajectory wall count {walls_seen} != expected {expected_walls}"
        )));
    }
    let expected_rows = expected_frames * expected_nodes;
    if rows_seen != expected_rows {
        return Err(CrashIoBridgeError::RoundtripMismatch(format!(
            "trajectory row count {rows_seen} != expected {expected_rows}"
        )));
    }
    Ok((expected_frames, rows_seen))
}

fn verify_gltf_frame_json(frame_json: &str, frame_index: usize) -> BridgeResult<()> {
    let opts = JsonOptions::strict(STRICT_JSON_MAX_BYTES, STRICT_JSON_MAX_DEPTH);
    let root = parse_json_with_options(frame_json, opts).map_err(|e| {
        CrashIoBridgeError::Export(format!("glTF frame {frame_index} JSON invalid: {e}"))
    })?;
    let version = root
        .get("asset")
        .and_then(|a| a.get("version"))
        .and_then(JsonValue::as_str);
    if version != Some("2.0") {
        return Err(CrashIoBridgeError::Export(format!(
            "glTF frame {frame_index} expected asset.version 2.0, got {version:?}"
        )));
    }
    let generator = root
        .get("asset")
        .and_then(|a| a.get("generator"))
        .and_then(JsonValue::as_str);
    if generator != Some(gltf_export::GENERATOR) {
        return Err(CrashIoBridgeError::Export(format!(
            "glTF frame {frame_index} unexpected asset.generator {generator:?}"
        )));
    }
    for key in ["meshes", "accessors", "buffers", "nodes"] {
        let non_empty = root
            .get(key)
            .and_then(JsonValue::as_array)
            .is_some_and(|a| !a.is_empty());
        if !non_empty {
            return Err(CrashIoBridgeError::Export(format!(
                "glTF frame {frame_index} missing non-empty '{key}' array"
            )));
        }
    }
    Ok(())
}

fn verify_gltf_replay(gltf: &GltfReplay, expected_frames: usize) -> BridgeResult<()> {
    if gltf.frames.len() != expected_frames {
        return Err(CrashIoBridgeError::RoundtripMismatch(format!(
            "glTF frame count {} != expected {expected_frames}",
            gltf.frames.len()
        )));
    }
    if !gltf.manifest.starts_with(gltf_export::MANIFEST_HEADER) {
        return Err(CrashIoBridgeError::Export(
            "glTF manifest missing gltf-replay 1 header".into(),
        ));
    }
    if let Some(first) = gltf.frames.first() {
        verify_gltf_frame_json(first, 0)?;
    }
    if gltf.frames.len() > 1
        && let Some(last) = gltf.frames.last()
    {
        verify_gltf_frame_json(last, gltf.frames.len() - 1)?;
    }
    Ok(())
}

// ------------------------------------------------------ canonical JSON emit

fn json_obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert(k.to_string(), v);
    }
    JsonValue::Object(map)
}

fn json_opt_f64(v: Option<f64>) -> JsonValue {
    match v {
        Some(n) if n.is_finite() => JsonValue::Float(norm_zero(n)),
        _ => JsonValue::Null,
    }
}

fn serialize_pretty_json(val: &JsonValue, label: &str) -> BridgeResult<String> {
    let mut text = to_json_pretty(val)
        .map_err(|e| CrashIoBridgeError::Export(format!("failed to serialize {label}: {e}")))?;
    text.push('\n');
    // Self-check parseability before emitting.
    parse_json_with_options(
        &text,
        JsonOptions::strict(STRICT_JSON_MAX_BYTES, STRICT_JSON_MAX_DEPTH),
    )
    .map_err(|e| CrashIoBridgeError::Export(format!("{label} self-check parse failed: {e}")))?;
    Ok(text)
}

struct VerificationJsonInputs<'a> {
    spec: &'a CrashIoBridgeSpec,
    body: &'a Body,
    sample_count: usize,
    first_contact_s: Option<f64>,
    max_beam_strain: f64,
    broken_beams: usize,
    lsdyna_source_sha256: Option<&'a str>,
    fidelity: &'a RoundtripFidelity,
    exported_entries: &'a [(&'static str, String, AssetKind, Vec<u8>)],
}

fn build_verification_json(inp: &VerificationJsonInputs<'_>) -> BridgeResult<String> {
    let artifacts_arr: Vec<JsonValue> = inp
        .exported_entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            json_obj(vec![
                ("bytes", JsonValue::Int(bytes.len() as i64)),
                ("file", JsonValue::String(file.clone())),
                ("kind", JsonValue::String(kind.as_str().to_string())),
                ("role", JsonValue::String((*role).to_string())),
                ("sha256", JsonValue::String(sha256_hex(bytes))),
            ])
        })
        .collect();

    let lsdyna_val = match inp.lsdyna_source_sha256 {
        Some(s) => JsonValue::String(s.to_string()),
        None => JsonValue::Null,
    };

    let root = json_obj(vec![
        (
            "body",
            json_obj(vec![
                ("beams", JsonValue::Int(inp.body.beams.len() as i64)),
                (
                    "bsn_version",
                    JsonValue::Int(i64::from(inp.fidelity.bsn_version)),
                ),
                ("materials", JsonValue::Int(inp.body.materials.len() as i64)),
                ("nodes", JsonValue::Int(inp.body.nodes.len() as i64)),
                ("planes", JsonValue::Int(inp.body.planes.len() as i64)),
                ("welds", JsonValue::Int(inp.body.welds.len() as i64)),
                (
                    "total_mass_kg",
                    JsonValue::Float(norm_zero(inp.fidelity.total_mass_after_kg)),
                ),
            ]),
        ),
        ("exported_artifacts", JsonValue::Array(artifacts_arr)),
        ("lsdyna_source_sha256", lsdyna_val),
        ("name", JsonValue::String(inp.spec.name.clone())),
        (
            "roundtrip",
            json_obj(vec![
                (
                    "bsn_canonical_byte_exact",
                    JsonValue::Bool(inp.fidelity.bsn_canonical_byte_exact),
                ),
                (
                    "bsn_structural_exact",
                    JsonValue::Bool(inp.fidelity.bsn_structural_exact),
                ),
                (
                    "gltf_byte_exact",
                    JsonValue::Bool(inp.fidelity.gltf_byte_exact),
                ),
                (
                    "gltf_frame_count",
                    JsonValue::Int(inp.fidelity.gltf_frame_count as i64),
                ),
                (
                    "gltf_structure",
                    JsonValue::String(inp.fidelity.gltf_structure.clone()),
                ),
                (
                    "mass_exact",
                    JsonValue::Bool(
                        inp.fidelity.total_mass_before_kg.to_bits()
                            == inp.fidelity.total_mass_after_kg.to_bits(),
                    ),
                ),
                (
                    "replay_canonical_byte_exact",
                    JsonValue::Bool(inp.fidelity.replay_canonical_byte_exact),
                ),
                (
                    "replay_positions_hash",
                    JsonValue::String(inp.fidelity.replay_positions_hash.clone()),
                ),
                (
                    "replay_structural_exact",
                    JsonValue::Bool(inp.fidelity.replay_structural_exact),
                ),
                (
                    "sim_roundtrip_bit_exact",
                    JsonValue::Bool(inp.fidelity.sim_roundtrip_bit_exact),
                ),
                (
                    "sim_state_hash_original",
                    JsonValue::String(inp.fidelity.sim_state_hash_original.clone()),
                ),
                (
                    "sim_state_hash_reparsed",
                    JsonValue::String(inp.fidelity.sim_state_hash_reparsed.clone()),
                ),
                (
                    "trajectory_byte_exact",
                    JsonValue::Bool(inp.fidelity.trajectory_byte_exact),
                ),
                (
                    "trajectory_frames_verified",
                    JsonValue::Int(inp.fidelity.trajectory_frames_verified as i64),
                ),
                (
                    "trajectory_rows_verified",
                    JsonValue::Int(inp.fidelity.trajectory_rows_verified as i64),
                ),
            ]),
        ),
        ("schema", JsonValue::String(VERIFICATION_SCHEMA.to_string())),
        (
            "simulation",
            json_obj(vec![
                ("broken_beams", JsonValue::Int(inp.broken_beams as i64)),
                ("dt_s", JsonValue::Float(norm_zero(inp.spec.dt_s))),
                (
                    "duration_s",
                    JsonValue::Float(norm_zero(inp.spec.duration_s())),
                ),
                ("first_contact_s", json_opt_f64(inp.first_contact_s)),
                (
                    "gravity_mps2",
                    JsonValue::Float(norm_zero(inp.spec.gravity_mps2)),
                ),
                (
                    "max_beam_strain",
                    JsonValue::Float(norm_zero(inp.max_beam_strain)),
                ),
                ("sample_count", JsonValue::Int(inp.sample_count as i64)),
                ("steps", JsonValue::Int(inp.spec.steps as i64)),
                ("substeps", JsonValue::Int(i64::from(inp.spec.substeps))),
            ]),
        ),
        (
            "source_kind",
            JsonValue::String(inp.spec.source.kind_id().to_string()),
        ),
        ("tool", JsonValue::String(BRIDGE_TOOL_NAME.to_string())),
        (
            "tool_version",
            JsonValue::String(BRIDGE_TOOL_VERSION.to_string()),
        ),
    ]);

    serialize_pretty_json(&root, "verification JSON")
}

fn build_manifest_json(
    spec: &CrashIoBridgeSpec,
    uri_prefix: &str,
    entries: &[(&'static str, String, AssetKind, Vec<u8>)],
) -> BridgeResult<String> {
    let artifact_list: Vec<JsonValue> = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            json_obj(vec![
                ("bytes", JsonValue::Int(bytes.len() as i64)),
                ("file", JsonValue::String(file.clone())),
                ("kind", JsonValue::String(kind.as_str().to_string())),
                ("role", JsonValue::String((*role).to_string())),
                ("sha256", JsonValue::String(sha256_hex(bytes))),
                ("uri", JsonValue::String(format!("{uri_prefix}/{file}"))),
            ])
        })
        .collect();

    let root = json_obj(vec![
        ("artifacts", JsonValue::Array(artifact_list)),
        ("name", JsonValue::String(spec.name.clone())),
        ("schema", JsonValue::String(MANIFEST_SCHEMA.to_string())),
        (
            "source_kind",
            JsonValue::String(spec.source.kind_id().to_string()),
        ),
        ("tool", JsonValue::String(BRIDGE_TOOL_NAME.to_string())),
        (
            "tool_version",
            JsonValue::String(BRIDGE_TOOL_VERSION.to_string()),
        ),
        ("uri_prefix", JsonValue::String(uri_prefix.to_string())),
    ]);

    serialize_pretty_json(&root, "manifest JSON")
}

// ------------------------------------------------------------ artifact I/O

fn io_err(path: &Path, e: std::io::Error) -> CrashIoBridgeError {
    CrashIoBridgeError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> CrashIoBridgeError {
    CrashIoBridgeError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Validates and normalizes `out_dir`, rejecting empty, non-UTF-8, control-character, and
/// `..` traversal paths before any filesystem call.
fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
    let Some(text) = out_dir.to_str() else {
        return Err(CrashIoBridgeError::InvalidPath(
            "output directory is not valid UTF-8".into(),
        ));
    };
    if text.is_empty() {
        return Err(CrashIoBridgeError::InvalidPath(
            "output directory is empty".into(),
        ));
    }
    if text.chars().any(char::is_control) {
        return Err(CrashIoBridgeError::InvalidPath(format!(
            "output directory {text:?} contains control characters"
        )));
    }
    if out_dir.components().any(|c| c == Component::ParentDir) {
        return Err(CrashIoBridgeError::InvalidPath(format!(
            "output directory {text:?} must not contain '..'"
        )));
    }
    let normalized: PathBuf = out_dir.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(CrashIoBridgeError::InvalidPath(
            "output directory is empty".into(),
        ));
    }
    Ok(normalized)
}

/// `symlink_metadata` of `path` without following symlinks, `None` if absent.
fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    let normalized: PathBuf = path.components().collect();
    match std::fs::symlink_metadata(&normalized) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&normalized, e)),
    }
}

/// Refuses symbolic links and non-directory entries.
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

/// Ensures `path` and every existing ancestor above it is a real directory (never a symlink).
fn require_real_ancestors(path: &Path) -> BridgeResult<()> {
    for anc in path.ancestors() {
        if anc.as_os_str().is_empty() {
            break;
        }
        match lstat(anc)? {
            Some(meta) => require_real_dir(anc, &meta)?,
            None => return Err(io_msg(anc, "ancestor vanished while checking path")),
        }
    }
    Ok(())
}

/// Creates `dir` and any missing parents one component at a time without crossing symlinks.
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
            None => return Err(io_msg(d, "directory vanished after creation")),
        }
    }
    Ok(())
}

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

/// Writes `files` into `job_dir` (`out_dir/<name>`) all-or-nothing, refusing symlinks on
/// any ancestor, `out_dir`, `job_dir`, or target file.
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
        if let Err(CrashIoBridgeError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Crash IO published, cleanup failed: {error}"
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
            if let CrashIoBridgeError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// -------------------------------------------------------------- entry point

/// Executes the Crash-Sim IO <-> Crash-Sim-Core / AssetDb bridge.
///
/// Validates the spec and output path fail-closed, constructs or ingests the crash body,
/// verifies deterministic BSN + simulation + replay + trajectory + glTF roundtrips,
/// emits all artifacts atomically into `out_dir/<name>/`, and registers them in `db`
/// with dependency edges (rolling back cleanly on any error).
pub fn run_crash_io_bridge(
    spec: &CrashIoBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<CrashIoBridgeReport, CrashIoBridgeError> {
    spec.validate()?;
    let out_dir = validate_out_dir(out_dir)?;

    // 1. Build or parse initial crash-sim-core Body.
    let (initial_body, lsdyna_source_sha256) = load_initial_body(&spec.source)?;

    // 2. BSN export -> parse -> re-export roundtrip & mass conservation check.
    let bsn_text = format::write(&initial_body);
    let bsn_version = detect_bsn_version(&bsn_text)?;
    let reparsed_body = format::parse(&bsn_text)
        .map_err(|e| CrashIoBridgeError::RoundtripMismatch(format!("BSN re-parse failed: {e}")))?;
    if reparsed_body != initial_body {
        return Err(CrashIoBridgeError::RoundtripMismatch(
            "BSN roundtrip changed Body structure".into(),
        ));
    }
    let bsn_rewritten = format::write(&reparsed_body);
    if bsn_rewritten != bsn_text {
        return Err(CrashIoBridgeError::RoundtripMismatch(
            "BSN canonical re-export differed from first export".into(),
        ));
    }
    let total_mass_before_kg = body_total_mass(&initial_body);
    let total_mass_after_kg = body_total_mass(&reparsed_body);
    if total_mass_before_kg.to_bits() != total_mass_after_kg.to_bits() {
        return Err(CrashIoBridgeError::RoundtripMismatch(format!(
            "total mass changed across BSN roundtrip: {total_mass_before_kg} -> {total_mass_after_kg}"
        )));
    }

    // 3. Deterministic dual simulation on original vs roundtripped Body.
    let sim_cfg = Config {
        duration: spec.duration_s(),
        dt: spec.dt_s,
        substeps: spec.substeps,
        drop_height: 0.0,
        tilt: false,
        edge: 1.0,
        gravity: spec.gravity_mps2,
    };
    let run_original = execute_sim(&sim_cfg, &initial_body)?;
    let run_reparsed = execute_sim(&sim_cfg, &reparsed_body)?;
    if run_original.state_hash_hex != run_reparsed.state_hash_hex
        || run_original.replay != run_reparsed.replay
        || !samples_bit_equal(&run_original.samples, &run_reparsed.samples)
    {
        return Err(CrashIoBridgeError::RoundtripMismatch(format!(
            "simulation diverged across BSN roundtrip: {} vs {}",
            run_original.state_hash_hex, run_reparsed.state_hash_hex
        )));
    }

    // 4. Replay (`rpl 1`) export -> parse -> re-export roundtrip.
    let replay_text = replay::write_replay(&run_original.replay);
    let reparsed_replay = replay::parse_replay(&replay_text).map_err(|e| {
        CrashIoBridgeError::RoundtripMismatch(format!("replay re-parse failed: {e}"))
    })?;
    if reparsed_replay != run_original.replay {
        return Err(CrashIoBridgeError::RoundtripMismatch(
            "replay roundtrip changed frame coordinates".into(),
        ));
    }
    let replay_rewritten = replay::write_replay(&reparsed_replay);
    if replay_rewritten != replay_text {
        return Err(CrashIoBridgeError::RoundtripMismatch(
            "replay canonical re-export differed from first export".into(),
        ));
    }
    let reparsed_pos_hash = hash_positions(&reparsed_replay)?;
    if reparsed_pos_hash != run_original.positions_hash_hex {
        return Err(CrashIoBridgeError::RoundtripMismatch(format!(
            "replay position hash diverged: {} vs {}",
            run_original.positions_hash_hex, reparsed_pos_hash
        )));
    }

    // 5. Trajectory v2 export & roundtrip verification.
    let trajectory_original =
        trajectory::body_text(&sim_cfg, &initial_body, spec.trajectory_stride)
            .map_err(CrashIoBridgeError::Export)?;
    let trajectory_reparsed =
        trajectory::body_text(&sim_cfg, &reparsed_body, spec.trajectory_stride)
            .map_err(CrashIoBridgeError::Export)?;
    if trajectory_original != trajectory_reparsed {
        return Err(CrashIoBridgeError::RoundtripMismatch(
            "trajectory v2 output diverged across BSN roundtrip".into(),
        ));
    }
    let total_steps = crash_sim_core::step_count(&sim_cfg);
    let expected_traj_frames = (total_steps / spec.trajectory_stride) as usize + 1;
    let (trajectory_frames_verified, trajectory_rows_verified) = verify_trajectory_v2(
        &trajectory_reparsed,
        reparsed_body.nodes.len(),
        reparsed_body.beams.len(),
        reparsed_body.planes.len(),
        expected_traj_frames,
    )?;

    // 6. glTF 2.0 export & roundtrip verification.
    let gltf_original = gltf_export::export_replay(
        &run_original.replay,
        &initial_body,
        spec.force_beams_gltf,
        spec.beam_radius_m,
    )
    .map_err(CrashIoBridgeError::Export)?;
    let gltf_reparsed = gltf_export::export_replay(
        &reparsed_replay,
        &reparsed_body,
        spec.force_beams_gltf,
        spec.beam_radius_m,
    )
    .map_err(CrashIoBridgeError::Export)?;
    if gltf_original != gltf_reparsed {
        return Err(CrashIoBridgeError::RoundtripMismatch(
            "glTF replay export diverged across roundtrip".into(),
        ));
    }
    verify_gltf_replay(&gltf_reparsed, run_original.replay.frames.len())?;
    let gltf_summary = gltf_export::summary(&gltf_reparsed);
    let deformed_gltf_json = gltf_reparsed
        .frames
        .last()
        .cloned()
        .ok_or_else(|| CrashIoBridgeError::Export("glTF export produced zero frames".into()))?;

    // 7. Build verification JSON and SHA-256 manifest JSON.
    let max_beam_strain = run_original
        .samples
        .iter()
        .map(|s| s.max_beam_strain)
        .fold(0.0_f64, f64::max);
    let broken_beams = run_original.breaks.len();
    let sample_count = run_original.samples.len();

    let fidelity = RoundtripFidelity {
        bsn_version,
        bsn_structural_exact: true,
        bsn_canonical_byte_exact: true,
        total_mass_before_kg,
        total_mass_after_kg,
        sim_state_hash_original: run_original.state_hash_hex,
        sim_state_hash_reparsed: run_reparsed.state_hash_hex,
        sim_roundtrip_bit_exact: true,
        replay_structural_exact: true,
        replay_canonical_byte_exact: true,
        replay_positions_hash: run_original.positions_hash_hex,
        trajectory_byte_exact: true,
        trajectory_frames_verified,
        trajectory_rows_verified,
        gltf_byte_exact: true,
        gltf_structure: gltf_reparsed.structure,
        gltf_frame_count: gltf_reparsed.frames.len(),
        gltf_summary,
    };

    let [
        bsn_file,
        rpl_file,
        traj_file,
        gltf_file,
        verification_file,
        manifest_file,
    ] = artifact_file_names(&spec.name);

    let mut entries: Vec<(&'static str, String, AssetKind, Vec<u8>)> = vec![
        (
            "body_bsn",
            bsn_file,
            AssetKind::Generic,
            bsn_text.clone().into_bytes(),
        ),
        (
            "replay_rpl",
            rpl_file,
            AssetKind::Generic,
            replay_text.clone().into_bytes(),
        ),
        (
            "trajectory_csv",
            traj_file,
            AssetKind::Generic,
            trajectory_reparsed.clone().into_bytes(),
        ),
        (
            "gltf_mesh",
            gltf_file,
            AssetKind::Mesh,
            deformed_gltf_json.clone().into_bytes(),
        ),
    ];

    let verification_json = build_verification_json(&VerificationJsonInputs {
        spec,
        body: &reparsed_body,
        sample_count,
        first_contact_s: run_original.first_contact_s,
        max_beam_strain,
        broken_beams,
        lsdyna_source_sha256: lsdyna_source_sha256.as_deref(),
        fidelity: &fidelity,
        exported_entries: &entries,
    })?;
    entries.push((
        "verification",
        verification_file,
        AssetKind::Generic,
        verification_json.clone().into_bytes(),
    ));

    let prefix = bridge_uri_prefix(&spec.name);
    let manifest_json = build_manifest_json(spec, &prefix, &entries)?;
    entries.push((
        "manifest",
        manifest_file,
        AssetKind::Generic,
        manifest_json.clone().into_bytes(),
    ));

    // 8. Stage AssetDb mutations on a clone first; commit only after atomic disk writes.
    let job_dir = out_dir.join(&spec.name);
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());

    for &(role, ref file, kind, ref bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            ("bridge".to_string(), spec.name.clone()),
            (
                "format".to_string(),
                file.rsplit('.').next().unwrap_or("").to_string(),
            ),
            ("role".to_string(), role.to_string()),
            ("sha256".to_string(), sha256.clone()),
            ("source".to_string(), spec.source.kind_id().to_string()),
            ("tool".to_string(), BRIDGE_TOOL_NAME.to_string()),
            ("tool_version".to_string(), BRIDGE_TOOL_VERSION.to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), kind, bytes.clone(), metadata);
        artifacts.push(CrashIoArtifact {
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

    let id_of = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| {
                CrashIoBridgeError::AssetDb(format!("{role} missing from staged publish"))
            })
    };
    let bsn_id = id_of("body_bsn")?;
    let rpl_id = id_of("replay_rpl")?;
    let traj_id = id_of("trajectory_csv")?;
    let gltf_id = id_of("gltf_mesh")?;
    let ver_id = id_of("verification")?;
    let man_id = id_of("manifest")?;

    let edges = [
        (rpl_id, bsn_id),
        (traj_id, bsn_id),
        (gltf_id, bsn_id),
        (gltf_id, rpl_id),
        (ver_id, bsn_id),
        (ver_id, rpl_id),
        (ver_id, traj_id),
        (ver_id, gltf_id),
        (man_id, bsn_id),
        (man_id, rpl_id),
        (man_id, traj_id),
        (man_id, gltf_id),
        (man_id, ver_id),
    ];
    for (dependent, depends_on) in edges {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| CrashIoBridgeError::AssetDb(e.to_string()))?;
    }

    for a in &artifacts {
        let verified = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !verified {
            return Err(CrashIoBridgeError::AssetDb(format!(
                "staged asset {} failed digest verification",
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

    Ok(CrashIoBridgeReport {
        name: spec.name.clone(),
        source_kind: spec.source.kind_id(),
        out_dir: job_dir,
        node_count: reparsed_body.nodes.len(),
        beam_count: reparsed_body.beams.len(),
        weld_count: reparsed_body.welds.len(),
        plane_count: reparsed_body.planes.len(),
        sample_count,
        first_contact_s: run_original.first_contact_s,
        max_beam_strain,
        broken_beams,
        lsdyna_source_sha256,
        fidelity,
        bsn_text,
        replay_text,
        trajectory_text: trajectory_reparsed,
        deformed_gltf_json,
        verification_json,
        manifest_json,
        artifacts,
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
    }

    thread_local! {
        static BLOCK_WRITE: Cell<bool> = const { Cell::new(false) };
    }
    pub(super) fn before_writes(stage: &Path, last: &str) {
        if BLOCK_WRITE.replace(false) {
            fs::write(stage.join(last), "independent").unwrap();
        }
    }

    #[test]
    fn occupied_final_staged_write_preserves_all_outputs_and_the_foreign_file() {
        let root = Scratch(crate::scratch::create_dir(std::env::temp_dir(), "crash-io"));
        let mut spec = CrashIoBridgeSpec::demo("sled");
        let mut db = AssetDb::new();
        let first = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        spec.steps += 1;
        BLOCK_WRITE.set(true);
        let failed = run_crash_io_bridge(&spec, &root.0, &mut db);
        let error = failed
            .expect_err("last staged write should fail")
            .to_string();
        assert!(!BLOCK_WRITE.get());
        assert!(db.records().eq(old.records()));
        for art in &first.artifacts {
            assert!(
                fs::read(&art.path).unwrap().as_slice()
                    == old.get_by_uri(&art.uri).unwrap().payload.as_slice()
            );
        }
        let final_name = &first.artifact("manifest").unwrap().file;
        let other = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path())
            .find(|path| path != &first.out_dir)
            .expect("lost a file we did not create")
            .join(final_name);
        assert_eq!(fs::read(&other).unwrap(), b"independent");
        assert!(error.contains(&other.display().to_string()), "{error}");
        let retry = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.replay_text, retry.replay_text);
        assert_eq!(fs::read(other).unwrap(), b"independent");
    }

    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        if let Some(change) = CHANGE.take() {
            change(stage, target);
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn rerun(change: Change, blocked: Option<&str>) {
        let root = Scratch(crate::scratch::create_dir(std::env::temp_dir(), "crash-io"));
        let mut spec = CrashIoBridgeSpec::demo("sled");
        let mut db = AssetDb::new();
        let first = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.out_dir;
        fs::write(job.join("notes"), "unchanged").unwrap();
        spec.steps += 1;
        CHANGE.set(Some(change));
        let error = run_crash_io_bridge(&spec, &root.0, &mut db)
            .expect_err("publication overwrote a late occupant");
        assert!(CHANGE.take().is_none(), "did not reach last install");
        assert!(matches!(error, CrashIoBridgeError::Io { .. }));
        assert!(db.records().eq(old.records()));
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
                    .map(|entry| entry.path().join(".previous").join(&art.file))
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
        let retry = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(retry.replay_text, first.replay_text);
        assert_eq!(retry.sample_count, spec.steps + 1);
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
    fn changed_replay_survives_rollback_of_a_failed_manifest_install() {
        rerun(
            |stage, target| {
                fs::write(target.parent().unwrap().join("sled.rpl"), "foreign").unwrap();
                fs::remove_file(stage.join(target.file_name().unwrap())).unwrap();
            },
            Some("replay_rpl"),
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

        let root = Scratch(crate::scratch::create_dir(std::env::temp_dir(), "crash-io"));
        let mut spec = CrashIoBridgeSpec::demo("sled");
        let mut db = AssetDb::new();
        let first = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let permissions = first.out_dir.metadata().unwrap().permissions();
        spec.steps += 1;
        CHANGE.set(Some(|_, target| {
            fs::set_permissions(target.parent().unwrap(), fs::Permissions::from_mode(0o555))
                .unwrap();
        }));
        let failed = run_crash_io_bridge(&spec, &root.0, &mut db);
        fs::set_permissions(&first.out_dir, permissions).unwrap();
        let error = failed
            .expect_err("final install succeeded under a read-only directory")
            .to_string();
        assert!(CHANGE.take().is_none());
        assert!(db.records().eq(old.records()));
        let previous = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path().join(".previous"))
            .find(|path| path.is_dir())
            .expect("failed restorations lost their backups");
        let retry = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.replay_text, retry.replay_text);
        for art in &first.artifacts {
            let backup = previous.join(&art.file);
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
        let root = Scratch(crate::scratch::create_dir(std::env::temp_dir(), "crash-io"));
        let mut spec = CrashIoBridgeSpec::demo("sled");
        let mut db = AssetDb::new();
        run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        spec.steps += 1;
        CHANGE.set(Some(|stage, _| {
            fs::write(stage.join(".previous/other"), "independent").unwrap();
        }));
        let second = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        assert!(CHANGE.take().is_none());
        let other = fs::read_dir(&root.0)
            .unwrap()
            .map(Result::unwrap)
            .map(|entry| entry.path().join(".previous/other"))
            .find(|path| path.is_file())
            .expect("cleanup removed an unrelated file");
        assert_eq!(fs::read(&other).unwrap(), b"independent");
        let replay = second.artifact("replay_rpl").unwrap();
        assert_eq!(
            fs::read_to_string(&replay.path).unwrap(),
            second.replay_text
        );
        assert_eq!(
            db.get(replay.asset_id).unwrap().payload.as_slice(),
            second.replay_text.as_bytes()
        );
        let retry = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        assert_eq!(second.verification_json, retry.verification_json);
        assert_eq!(fs::read(&other).unwrap(), b"independent");
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_failure_after_publication_reports_the_stage_and_adopts_assets() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        const CHILD: &str = "FORGE_TEST_CRASH_IO_CLEANUP_CHILD";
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
                stderr.contains("cleanup") && stderr.contains(".sled.staging-"),
                "{stderr}"
            );
            return;
        }

        let root = Scratch(crate::scratch::create_dir(std::env::temp_dir(), "crash-io"));
        let mut spec = CrashIoBridgeSpec::demo("sled");
        let mut db = AssetDb::new();
        let first = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        spec.steps += 1;
        let permissions = root.0.metadata().unwrap().permissions();
        CHANGE.set(Some(|stage, _| {
            fs::set_permissions(stage.parent().unwrap(), fs::Permissions::from_mode(0o555))
                .unwrap();
        }));
        let result = run_crash_io_bridge(&spec, &root.0, &mut db);
        fs::set_permissions(&root.0, permissions).unwrap();
        let second = result.unwrap();
        assert!(CHANGE.take().is_none());
        assert_eq!(
            fs::read_dir(&root.0).unwrap().count(),
            2,
            "staging removal must really fail"
        );
        assert_ne!(first.replay_text, second.replay_text);
        for art in &second.artifacts {
            assert!(
                db.get_by_uri(&art.uri).unwrap().payload.as_slice() == fs::read(&art.path).unwrap()
            );
        }
        let retry = run_crash_io_bridge(&spec, &root.0, &mut db).unwrap();
        assert_eq!(second.replay_text, retry.replay_text);
    }
}
