//! IW8-D: Crash Race <-> Crash-Sim / Game-Runtime / MediaIO / AssetDb bridge.
//!
//! Runs a whole deterministic race through the real game-layer racing logic of
//! [`crash_race`] and couples it with [`crash_sim`] barrier impacts and the
//! [`game_runtime`] fixed-step tick scheduler:
//!
//! 1. The `.track` text is parsed strictly by [`crash_race::track::Track::parse`]. The
//!    centreline (re-indexed so arc length 0 is the start line) gets its curvature and target
//!    speeds from [`crash_race::speed_profile`].
//! 2. The starting grid comes from qualifying via [`crash_race::start_grid::build_grid`]; each car
//!    starts `grid + slot offset` metres behind the start line.
//! 3. A [`game_runtime::GameRuntime`] owns one entity per car and is stepped once per tick with
//!    [`game_runtime::GameRuntime::step_fixed`]; the bridge drives each entity along the
//!    centreline at `pace x profile speed` and checks that the runtime lands it on the track.
//!    Telemetry frames are scheduled every `frame_stride` ticks and carry the runtime state
//!    checksum and live [`crash_race::standings::compute`] classification.
//! 4. Every start/finish and checkpoint crossing is timed (sub-tick interpolation, ms) with a
//!    [`crash_race::lap_timer::LapTimer`].
//! 5. Scripted barrier incidents are simulated as real [`crash_sim::Sim`] runs of a small
//!    crush-zone vehicle lattice at the barrier-normal closing speed. The CFC 60 pulse
//!    ([`crash_sim::pulse`]) gives the peak deceleration and delta-v; the maximum crush decides
//!    whether the car retires (DNF) or loses `recovery_s + delta_v / a_accel` seconds.
//! 6. The final standings feed [`crash_race::race_points::award`] (with the fastest-lap bonus), a
//!    [`crash_race::race_points::Championship`] and a multiplayer Elo update
//!    ([`crash_race::elo_rating::RatingTable::record_race`]).
//!
//! The whole race is run twice from scratch and must reproduce the telemetry byte for byte.
//!
//! Artifacts (written all-or-nothing into `out_dir/<name>/`, never through a symlink):
//! `race_telemetry.json` (deterministic race telemetry), `race_summary.png` (track map coloured
//! by target speed with checkpoints and incidents, plus the points standings) and
//! `delivery_manifest.json` (SHA-256 delivery manifest). All three are published into
//! [`asset_db::AssetDb`] with dependency edges (`summary -> telemetry`, `manifest -> telemetry`,
//! `manifest -> summary`); the database is staged on a copy and only committed once every file
//! is in place.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use crate::bridge_support::{is_windows_reserved_name, json_quoted};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use crash_race::elo_rating::{RaceResult, RatingConfig, RatingTable};
use crash_race::lap_timer::{CrossEvent, LapTimer, LapTimerConfig};
use crash_race::race_points::{self, Championship, Finish, PointsTable};
use crash_race::speed_profile;
use crash_race::standings::{self, Entrant, Standing, Status};
use crash_race::start_grid::{self, GridLayout, QualiEntry};
use crash_race::track::Track;
use crash_race::vec3::Vec3 as RaceVec3;
use crash_sim::pulse;
use crash_sim::solver::body_step_error;
use crash_sim::statehash::Hasher;
use crash_sim::vec3::Vec3 as SimVec3;
use crash_sim::{Config as SimConfig, Sim};
use crash_sim_core::model::{Body, BodyBeam, Group, Material, Node, Plane as BodyPlane, Velocity};
use game_runtime::{GameRuntime, NavGrid};

// ------------------------------------------------------------------ constants

/// URI scheme/prefix of every artifact this bridge publishes.
pub const URI_PREFIX: &str = "game://crash_race_bridge";
/// Schema id of `race_telemetry.json`.
pub const TELEMETRY_SCHEMA: &str = "forge.crash_race.telemetry.v1";
/// Schema id of `delivery_manifest.json`.
pub const MANIFEST_SCHEMA: &str = "forge.crash_race.delivery_manifest.v1";
/// Provenance tool name recorded in artifact metadata.
pub const BRIDGE_TOOL_NAME: &str = "desktop-studio.crash_race_bridge";
/// Provenance tool version recorded in artifact metadata.
pub const BRIDGE_TOOL_VERSION: &str = "1.0.0";

/// File name of the race telemetry JSON.
pub const TELEMETRY_FILE: &str = "race_telemetry.json";
/// File name of the track / standings summary PNG.
pub const SUMMARY_FILE: &str = "race_summary.png";
/// File name of the SHA-256 delivery manifest.
pub const MANIFEST_FILE: &str = "delivery_manifest.json";
/// Artifact roles in publish order.
pub const ROLES: [&str; 3] = ["telemetry", "summary", "manifest"];

/// Longest accepted run name, bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Largest accepted `.track` text, bytes.
pub const MAX_TRACK_BYTES: usize = 64 * 1024;
/// Most centreline points accepted.
pub const MAX_TRACK_POINTS: usize = 4096;
/// Accepted race distance (laps).
pub const LAPS_RANGE: (u32, u32) = (1, 50);
/// Accepted game-runtime tick rate (Hz).
pub const TICK_HZ_RANGE: (u32, u32) = (10, 480);
/// Accepted telemetry frame stride (ticks per frame).
pub const FRAME_STRIDE_RANGE: (u32, u32) = (1, 600);
/// Accepted number of cars.
pub const CARS_RANGE: (usize, usize) = (2, 16);
/// Most scripted incidents.
pub const MAX_INCIDENTS: usize = 32;
/// Accepted tyre friction coefficient.
pub const MU_RANGE: (f64, f64) = (0.1, 3.0);
/// Accepted acceleration limit (m/s^2).
pub const ACCEL_RANGE_MPS2: (f64, f64) = (0.5, 20.0);
/// Accepted braking limit (m/s^2).
pub const BRAKE_RANGE_MPS2: (f64, f64) = (0.5, 60.0);
/// Accepted top speed (m/s).
pub const V_MAX_RANGE_MPS: (f64, f64) = (5.0, 90.0);
/// Accepted car pace (fraction of the target speed profile).
pub const PACE_RANGE: (f64, f64) = (0.5, 1.0);
/// Accepted car mass (kg).
pub const MASS_RANGE_KG: (f64, f64) = (500.0, 2500.0);
/// Accepted barrier glance angle (degrees between the car's path and the barrier).
pub const GLANCE_RANGE_DEG: (f64, f64) = (2.0, 25.0);
/// Accepted crush above which an impacted car retires (m).
pub const DNF_CRUSH_RANGE_M: (f64, f64) = (0.02, 0.6);
/// Accepted fixed recovery time after a survivable impact (s).
pub const RECOVERY_RANGE_S: (f64, f64) = (0.0, 60.0);
/// Accepted race time budget (s).
pub const MAX_RACE_RANGE_S: (f64, f64) = (10.0, 7200.0);
/// Most game-runtime ticks per race.
pub const MAX_TICKS: u64 = 2_000_000;
/// Most telemetry frames per race.
pub const MAX_FRAMES: u64 = 20_000;
/// Accepted summary width (px).
pub const PLOT_WIDTH_RANGE: (u32, u32) = (256, 2048);
/// Accepted summary height (px).
pub const PLOT_HEIGHT_RANGE: (u32, u32) = (192, 2048);
/// Shortest ideal lap (s): keeps the lap timer's jitter guard meaningful.
pub const MIN_IDEAL_LAP_S: f64 = 2.0;
/// Lap timer jitter guard (ms).
pub const MIN_LAP_MS: u64 = 1000;

/// Standard gravity (m/s^2).
pub const STANDARD_G: f64 = 9.80665;
/// CFC class of the impact pulse.
pub const IMPACT_CFC: f64 = 60.0;
/// Output step of an impact simulation (s); 4 kHz is well above 10 x CFC 60.
pub const IMPACT_DT_S: f64 = 2.5e-4;
/// Output steps of an impact simulation (120 ms).
pub const IMPACT_STEPS: usize = 480;
/// Bumper-to-barrier gap at the start of an impact simulation (m).
pub const IMPACT_GAP_M: f64 = 0.02;
/// Crush zone length of the impact lattice (m).
pub const CRUSH_LEN_M: f64 = 1.5;
/// Cabin length of the impact lattice (m).
pub const CABIN_LEN_M: f64 = 2.0;
/// Half width of the impact lattice (m).
pub const HALF_WIDTH_M: f64 = 0.8;
/// Bottom and top of the impact lattice (m).
pub const LATTICE_Y_M: (f64, f64) = (0.3, 1.1);
/// Crush-zone natural frequency (rad/s): axial crush stiffness = mass x omega^2.
pub const CRUSH_OMEGA_RAD_S: f64 = 80.0;
/// Crush-zone damping ratio.
pub const CRUSH_DAMPING_RATIO: f64 = 0.2;
/// Largest elastic crush estimate accepted, as a fraction of [`CRUSH_LEN_M`].
pub const CRUSH_CAPACITY_FRACTION: f64 = 0.4;
/// Fewest physics substeps per impact output step.
pub const MIN_SUBSTEPS: u32 = 4;
/// Most physics substeps per impact output step.
pub const MAX_SUBSTEPS: u32 = 256;

const NODES_PER_SECTION: usize = 4;
const FRONT_MASS_FRACTION: f64 = 0.2;
const FRAME_STIFFNESS_FACTOR: f64 = 20.0;
const SHEAR_STIFFNESS_FACTOR: f64 = 0.25;
const FRAME_DAMPING_RATIO: f64 = 0.05;
const RUNTIME_POS_TOL: f64 = 1e-6;

// ------------------------------------------------------------------ errors

/// Errors of [`run_crash_race_bridge`] and [`CrashRaceBridgeSpec::validate`].
#[derive(Debug, Clone, PartialEq)]
pub enum CrashRaceBridgeError {
    /// A spec field is out of range, not finite, inconsistent or not portable.
    InvalidSpec(String),
    /// The output directory is not a safe path.
    InvalidPath(String),
    /// The race logic (crash_race) refused its input.
    Race(String),
    /// The game runtime disagreed with the scheduled race state.
    Runtime(String),
    /// An impact simulation failed or became unstable.
    Impact(String),
    /// Two runs of the same spec did not agree byte for byte.
    ReplayMismatch { run_a: String, run_b: String },
    /// The summary image could not be encoded.
    Render(String),
    /// File-system failure (or a refused symlink / non-file target).
    Io { path: String, message: String },
    /// Publishing into the asset database failed.
    AssetDb(String),
}

impl fmt::Display for CrashRaceBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid crash race spec: {m}"),
            Self::InvalidPath(m) => write!(f, "invalid output path: {m}"),
            Self::Race(m) => write!(f, "race logic failed: {m}"),
            Self::Runtime(m) => write!(f, "game runtime failed: {m}"),
            Self::Impact(m) => write!(f, "impact simulation failed: {m}"),
            Self::ReplayMismatch { run_a, run_b } => write!(
                f,
                "non-deterministic race replay: run_a={run_a}, run_b={run_b}"
            ),
            Self::Render(m) => write!(f, "summary render failed: {m}"),
            Self::Io { path, message } => write!(f, "I/O error at {path}: {message}"),
            Self::AssetDb(m) => write!(f, "asset database error: {m}"),
        }
    }
}

impl std::error::Error for CrashRaceBridgeError {}

type BridgeResult<T> = Result<T, CrashRaceBridgeError>;

fn invalid(msg: impl Into<String>) -> CrashRaceBridgeError {
    CrashRaceBridgeError::InvalidSpec(msg.into())
}

fn race_err(msg: impl fmt::Display) -> CrashRaceBridgeError {
    CrashRaceBridgeError::Race(msg.to_string())
}

// ------------------------------------------------------------------ spec

/// One car in the race.
#[derive(Debug, Clone, PartialEq)]
pub struct CarSpec {
    /// Unique car / driver id.
    pub car_id: u32,
    /// Fraction of the target speed profile this car drives at.
    pub pace: f64,
    /// Best qualifying lap (ms), `None` for no time (starts at the back).
    pub quali_best_ms: Option<u32>,
    /// Vehicle mass (kg), used by the impact simulation.
    pub mass_kg: f64,
}

/// One scripted barrier incident.
#[derive(Debug, Clone, PartialEq)]
pub struct IncidentSpec {
    /// Car that hits the barrier.
    pub car_id: u32,
    /// Race lap (1-based) on which it happens.
    pub lap: u32,
    /// Fraction of that lap (from the start line) at which it happens, `[0, 1)`.
    pub lap_fraction: f64,
    /// Angle between the car's path and the barrier (degrees).
    pub glance_deg: f64,
}

/// Everything needed to run one race and publish its telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashRaceBridgeSpec {
    /// Run name: the job directory and URI segment. ASCII letters, digits, `_` and `-`.
    pub name: String,
    /// The track in the crash-race `.track` format.
    pub track_text: String,
    /// Race distance (laps).
    pub laps: u32,
    /// Game-runtime fixed tick rate (Hz).
    pub tick_hz: u32,
    /// Telemetry frame every this many ticks.
    pub frame_stride: u32,
    /// Tyre friction coefficient of the speed profile.
    pub mu: f64,
    /// Acceleration limit of the speed profile (m/s^2).
    pub a_accel: f64,
    /// Braking limit of the speed profile (m/s^2).
    pub a_brake: f64,
    /// Top speed of the speed profile (m/s).
    pub v_max: f64,
    /// Grid layout columns.
    pub grid_columns: u32,
    /// The field.
    pub cars: Vec<CarSpec>,
    /// Scripted barrier incidents.
    pub incidents: Vec<IncidentSpec>,
    /// Crush at or above which an impacted car retires (m).
    pub dnf_crush_m: f64,
    /// Fixed time lost after a survivable impact, on top of regaining the lost speed (s).
    pub recovery_s: f64,
    /// Race time budget: the race must be over by then (s).
    pub max_race_s: f64,
    /// Summary PNG width (px).
    pub plot_width: u32,
    /// Summary PNG height (px).
    pub plot_height: u32,
}

/// A closed stadium track (two straights and two polygonal semicircles, 16 points) in the
/// `.track` format, start at point 0, checkpoints at both turn apexes.
pub fn stadium_track_text(straight_m: f64, radius_m: f64, width_m: f64, grid_m: f64) -> String {
    let (s, r) = (straight_m, radius_m);
    let mut pts: Vec<[f64; 2]> = vec![[0.0, 0.0], [s / 2.0, 0.0], [s, 0.0]];
    for a in [-60.0_f64, -30.0, 0.0, 30.0, 60.0] {
        let a = a.to_radians();
        pts.push([s + r * a.cos(), r + r * a.sin()]);
    }
    pts.extend([[s, 2.0 * r], [s / 2.0, 2.0 * r], [0.0, 2.0 * r]]);
    for a in [120.0_f64, 150.0, 180.0, 210.0, 240.0] {
        let a = a.to_radians();
        pts.push([r * a.cos(), r + r * a.sin()]);
    }
    let mut o = String::from("track 1\n");
    let _ = writeln!(o, "width {}", fx(width_m, 3));
    o.push_str("start 0\n");
    let _ = writeln!(o, "grid {}", fx(grid_m, 3));
    o.push_str("checkpoint 5\ncheckpoint 13\n");
    for p in pts {
        let _ = writeln!(o, "point {} {}", fx(p[0], 3), fx(p[1], 3));
    }
    o
}

impl CrashRaceBridgeSpec {
    /// A three-lap, four-car sprint on a ~980 m stadium with one light and one heavy barrier
    /// incident, 60 Hz ticks and a telemetry frame every 6 ticks.
    pub fn sprint(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            track_text: stadium_track_text(300.0, 60.0, 14.0, 20.0),
            laps: 3,
            tick_hz: 60,
            frame_stride: 6,
            mu: 1.2,
            a_accel: 6.0,
            a_brake: 12.0,
            v_max: 60.0,
            grid_columns: 2,
            cars: vec![
                CarSpec {
                    car_id: 7,
                    pace: 0.97,
                    quali_best_ms: Some(31_250),
                    mass_kg: 1100.0,
                },
                CarSpec {
                    car_id: 11,
                    pace: 0.99,
                    quali_best_ms: Some(30_980),
                    mass_kg: 1050.0,
                },
                CarSpec {
                    car_id: 23,
                    pace: 0.95,
                    quali_best_ms: Some(31_900),
                    mass_kg: 1200.0,
                },
                CarSpec {
                    car_id: 42,
                    pace: 0.93,
                    quali_best_ms: None,
                    mass_kg: 1300.0,
                },
            ],
            incidents: vec![
                IncidentSpec {
                    car_id: 11,
                    lap: 2,
                    lap_fraction: 0.15,
                    glance_deg: 5.0,
                },
                IncidentSpec {
                    car_id: 42,
                    lap: 2,
                    lap_fraction: 0.55,
                    glance_deg: 22.0,
                },
            ],
            dnf_crush_m: 0.07,
            recovery_s: 4.0,
            max_race_s: 600.0,
            plot_width: 640,
            plot_height: 360,
        }
    }

    /// Fail-closed validation of every field that does not need the parsed track.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_name(&self.name)?;
        if self.track_text.is_empty() || self.track_text.len() > MAX_TRACK_BYTES {
            return Err(invalid(format!(
                "track_text must be 1..={MAX_TRACK_BYTES} bytes"
            )));
        }
        in_range_u32("laps", self.laps, LAPS_RANGE)?;
        in_range_u32("tick_hz", self.tick_hz, TICK_HZ_RANGE)?;
        in_range_u32("frame_stride", self.frame_stride, FRAME_STRIDE_RANGE)?;
        in_range("mu", self.mu, MU_RANGE)?;
        in_range("a_accel", self.a_accel, ACCEL_RANGE_MPS2)?;
        in_range("a_brake", self.a_brake, BRAKE_RANGE_MPS2)?;
        in_range("v_max", self.v_max, V_MAX_RANGE_MPS)?;
        in_range("dnf_crush_m", self.dnf_crush_m, DNF_CRUSH_RANGE_M)?;
        in_range("recovery_s", self.recovery_s, RECOVERY_RANGE_S)?;
        in_range("max_race_s", self.max_race_s, MAX_RACE_RANGE_S)?;
        in_range_u32("plot_width", self.plot_width, PLOT_WIDTH_RANGE)?;
        in_range_u32("plot_height", self.plot_height, PLOT_HEIGHT_RANGE)?;
        if self.grid_columns == 0 || self.grid_columns > 4 {
            return Err(invalid(format!(
                "grid_columns {} out of range 1..=4",
                self.grid_columns
            )));
        }
        let ticks = self.max_ticks();
        if ticks > MAX_TICKS {
            return Err(invalid(format!(
                "max_race_s * tick_hz = {ticks} ticks exceeds {MAX_TICKS}"
            )));
        }
        let frames = ticks.div_ceil(u64::from(self.frame_stride)) + 1;
        if frames > MAX_FRAMES {
            return Err(invalid(format!(
                "up to {frames} telemetry frames exceeds {MAX_FRAMES} (raise frame_stride)"
            )));
        }

        if self.cars.len() < CARS_RANGE.0 || self.cars.len() > CARS_RANGE.1 {
            return Err(invalid(format!(
                "car count {} out of range {}..={}",
                self.cars.len(),
                CARS_RANGE.0,
                CARS_RANGE.1
            )));
        }
        let mut ids = BTreeSet::new();
        for c in &self.cars {
            if !ids.insert(c.car_id) {
                return Err(invalid(format!("duplicate car_id {}", c.car_id)));
            }
            in_range(&format!("car {} pace", c.car_id), c.pace, PACE_RANGE)?;
            in_range(
                &format!("car {} mass_kg", c.car_id),
                c.mass_kg,
                MASS_RANGE_KG,
            )?;
            if c.quali_best_ms == Some(0) {
                return Err(invalid(format!(
                    "car {} quali_best_ms must be positive",
                    c.car_id
                )));
            }
        }

        if self.incidents.len() > MAX_INCIDENTS {
            return Err(invalid(format!(
                "{} incidents exceeds {MAX_INCIDENTS}",
                self.incidents.len()
            )));
        }
        let mut seen = BTreeSet::new();
        for (i, inc) in self.incidents.iter().enumerate() {
            if !ids.contains(&inc.car_id) {
                return Err(invalid(format!(
                    "incident {i} names unknown car_id {}",
                    inc.car_id
                )));
            }
            if inc.lap == 0 || inc.lap > self.laps {
                return Err(invalid(format!(
                    "incident {i} lap {} out of range 1..={}",
                    inc.lap, self.laps
                )));
            }
            if !inc.lap_fraction.is_finite() || !(0.0..1.0).contains(&inc.lap_fraction) {
                return Err(invalid(format!(
                    "incident {i} lap_fraction {} must be finite and in [0, 1)",
                    inc.lap_fraction
                )));
            }
            in_range(
                &format!("incident {i} glance_deg"),
                inc.glance_deg,
                GLANCE_RANGE_DEG,
            )?;
            if !seen.insert((inc.car_id, inc.lap, inc.lap_fraction.to_bits())) {
                return Err(invalid(format!("incident {i} duplicates an earlier one")));
            }
        }
        Ok(())
    }

    /// Tick budget of the race.
    pub fn max_ticks(&self) -> u64 {
        let t = (self.max_race_s * f64::from(self.tick_hz)).ceil();
        if (0.0..1.0e18).contains(&t) {
            t as u64
        } else {
            u64::MAX
        }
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

fn in_range_u32(what: &str, v: u32, (lo, hi): (u32, u32)) -> BridgeResult<()> {
    if v < lo || v > hi {
        return Err(invalid(format!("{what} {v} out of range {lo}..={hi}")));
    }
    Ok(())
}

/// Returns the canonical URI prefix of a run.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

// ------------------------------------------------------------------ report types

/// Track facts derived from the parsed track and its speed profile.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackSummary {
    pub point_count: usize,
    pub length_m: f64,
    pub checkpoint_count: usize,
    /// Arc length of every checkpoint from the start line (m).
    pub checkpoint_s_m: Vec<f64>,
    pub min_speed_mps: f64,
    pub max_speed_mps: f64,
    pub max_abs_curvature: f64,
    /// Lap time at full pace along the speed profile (ms).
    pub ideal_lap_ms: u64,
}

/// One starting grid slot.
#[derive(Debug, Clone, PartialEq)]
pub struct GridEntry {
    pub position: u32,
    pub car_id: u32,
    pub row: u32,
    pub column: u32,
    pub offset_m: [f64; 2],
}

/// Crash-sim telemetry of one barrier incident.
#[derive(Debug, Clone, PartialEq)]
pub struct ImpactTelemetry {
    pub car_id: u32,
    pub lap: u32,
    pub lap_fraction: f64,
    pub glance_deg: f64,
    /// Race clock at impact (ms).
    pub at_ms: u64,
    /// World position of the impact (x, z).
    pub position: [f64; 2],
    pub impact_speed_mps: f64,
    /// Barrier-normal closing speed simulated by crash-sim (m/s).
    pub closing_speed_mps: f64,
    pub substeps: u32,
    pub first_contact_s: f64,
    /// Delta-v of the CFC 60 cabin pulse (m/s).
    pub delta_v_mps: f64,
    /// Cabin delta-v from the raw velocities (m/s).
    pub measured_delta_v_mps: f64,
    pub peak_g: f64,
    pub peak_time_s: f64,
    pub max_crush_m: f64,
    pub max_beam_strain: f64,
    /// Barrier-normal rebound speed (m/s, >= 0).
    pub rebound_speed_mps: f64,
    /// Chained crash-sim state hash of the whole impact.
    pub state_hash: u64,
    /// The car retired from this impact.
    pub retired: bool,
    /// Time lost (s) when not retired.
    pub time_loss_s: f64,
}

/// Final per-car result.
#[derive(Debug, Clone, PartialEq)]
pub struct CarResult {
    pub car_id: u32,
    pub grid_position: u32,
    /// `"finished"` or `"dnf"`.
    pub status: &'static str,
    /// Finish time (finished) or retirement time (DNF), ms.
    pub time_ms: u64,
    /// Race clock when the car first crossed the start line (ms).
    pub start_line_ms: Option<u64>,
    pub laps_ms: Vec<u64>,
    pub sectors_ms: Vec<Vec<u64>>,
    pub best_lap_ms: Option<u64>,
    pub theoretical_best_ms: Option<u64>,
    pub distance_m: f64,
}

/// Final classification row.
#[derive(Debug, Clone, PartialEq)]
pub struct StandingRow {
    pub position: u32,
    pub car_id: u32,
    pub gap_to_leader_ms: Option<i64>,
    pub gap_ahead_ms: Option<i64>,
    pub laps_behind: u32,
    pub classified: bool,
    pub points: u32,
}

/// Elo rating change of one driver.
#[derive(Debug, Clone, PartialEq)]
pub struct RatingRow {
    pub car_id: u32,
    pub before: f64,
    pub after: f64,
    pub delta: f64,
}

/// Replay verification of the two independent race runs.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayVerification {
    pub run_a_sha256: String,
    pub run_b_sha256: String,
    pub runtime_checksum: u64,
    pub byte_exact: bool,
}

/// One published artifact.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashRaceArtifact {
    pub role: &'static str,
    pub file: &'static str,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Structured result of [`run_crash_race_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct CrashRaceBridgeReport {
    pub name: String,
    pub job_dir: PathBuf,
    pub track: TrackSummary,
    pub grid: Vec<GridEntry>,
    /// Game-runtime ticks run.
    pub ticks: u64,
    /// Telemetry frames captured.
    pub frame_count: usize,
    pub incidents: Vec<ImpactTelemetry>,
    /// Per-car results in car id order.
    pub cars: Vec<CarResult>,
    pub standings: Vec<StandingRow>,
    /// Fastest lap `(car_id, ms)`.
    pub fastest_lap: Option<(u32, u64)>,
    /// Championship standings `(car_id, points)` after this race.
    pub championship: Vec<(u32, u32)>,
    pub ratings: Vec<RatingRow>,
    pub replay: ReplayVerification,
    pub artifacts: Vec<CrashRaceArtifact>,
    pub telemetry_json: String,
    pub manifest_json: String,
}

impl CrashRaceBridgeReport {
    /// The artifact with this role, if published.
    pub fn artifact(&self, role: &str) -> Option<&CrashRaceArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }

    /// The result of this car, if it raced.
    pub fn car(&self, car_id: u32) -> Option<&CarResult> {
        self.cars.iter().find(|c| c.car_id == car_id)
    }
}

// ------------------------------------------------------------------ course

/// The centreline re-indexed from the start line, with arc lengths and target speeds.
#[derive(Debug, Clone)]
struct Course {
    pts: Vec<[f64; 2]>,
    /// Arc length at every point; `cum[n]` is the loop length.
    cum: Vec<f64>,
    speed: Vec<f64>,
    length: f64,
    cp_s: Vec<f64>,
    ideal_lap_s: f64,
    max_abs_curvature: f64,
}

impl Course {
    fn build(track: &Track, spec: &CrashRaceBridgeSpec) -> BridgeResult<Self> {
        let n = track.points.len();
        if n > MAX_TRACK_POINTS {
            return Err(invalid(format!(
                "track has {n} points, more than {MAX_TRACK_POINTS}"
            )));
        }
        let pts: Vec<[f64; 2]> = (0..n)
            .map(|i| track.points[(track.start + i) % n])
            .collect();
        let path: Vec<RaceVec3> = pts.iter().map(|p| RaceVec3::new(p[0], 0.0, p[1])).collect();
        let k = speed_profile::curvature(&path).map_err(race_err)?;
        let speed = speed_profile::profile(
            &path,
            spec.mu,
            STANDARD_G,
            spec.a_accel,
            spec.a_brake,
            spec.v_max,
        )
        .map_err(race_err)?;
        let mut cum = Vec::with_capacity(n + 1);
        cum.push(0.0);
        for i in 0..n {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let d = (b[0] - a[0]).hypot(b[1] - a[1]);
            cum.push(cum[i] + d);
        }
        let length = cum[n];
        let cp_s: Vec<f64> = track
            .checkpoints
            .iter()
            .map(|&c| cum[(c + n - track.start) % n])
            .collect();
        let ideal_lap_s: f64 = (0..n)
            .map(|i| (cum[i + 1] - cum[i]) / (0.5 * (speed[i] + speed[(i + 1) % n])))
            .sum();
        let max_abs_curvature = k.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
        let all_finite = speed.iter().all(|v| v.is_finite() && *v > 0.0)
            && length.is_finite()
            && length > 0.0
            && ideal_lap_s.is_finite();
        if !all_finite {
            return Err(race_err("speed profile is not finite and positive"));
        }
        if ideal_lap_s < MIN_IDEAL_LAP_S {
            return Err(invalid(format!(
                "ideal lap {ideal_lap_s:.3} s is shorter than {MIN_IDEAL_LAP_S} s"
            )));
        }
        Ok(Self {
            pts,
            cum,
            speed,
            length,
            cp_s,
            ideal_lap_s,
            max_abs_curvature,
        })
    }

    /// World position (x, z) and target speed at arc length `s` (wrapped onto the loop).
    fn sample(&self, s: f64) -> ([f64; 2], f64) {
        let n = self.pts.len();
        let u = s.rem_euclid(self.length);
        let i = self
            .cum
            .partition_point(|&c| c <= u)
            .saturating_sub(1)
            .min(n - 1);
        let seg = self.cum[i + 1] - self.cum[i];
        let f = if seg > 0.0 {
            ((u - self.cum[i]) / seg).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (a, b) = (self.pts[i], self.pts[(i + 1) % n]);
        let (va, vb) = (self.speed[i], self.speed[(i + 1) % n]);
        (
            [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f],
            va + (vb - va) * f,
        )
    }

    fn summary(&self) -> TrackSummary {
        TrackSummary {
            point_count: self.pts.len(),
            length_m: self.length,
            checkpoint_count: self.cp_s.len(),
            checkpoint_s_m: self.cp_s.clone(),
            min_speed_mps: self.speed.iter().copied().fold(f64::INFINITY, f64::min),
            max_speed_mps: self.speed.iter().copied().fold(0.0, f64::max),
            max_abs_curvature: self.max_abs_curvature,
            ideal_lap_ms: ms_of(self.ideal_lap_s),
        }
    }
}

fn ms_of(t_s: f64) -> u64 {
    (t_s * 1000.0).round().max(0.0) as u64
}

// ------------------------------------------------------------------ impact simulation

fn node_id(section: usize, corner: usize) -> u32 {
    (section * NODES_PER_SECTION + corner) as u32 + 1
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

/// (rail stiffness, shear stiffness, rail damping, frame stiffness, frame damping) N/m, N s/m.
fn lattice_rates(mass_kg: f64) -> (f64, f64, f64, f64, f64) {
    let k_total = mass_kg * CRUSH_OMEGA_RAD_S * CRUSH_OMEGA_RAD_S;
    let rail = k_total / 4.0;
    let shear = SHEAR_STIFFNESS_FACTOR * rail;
    let rail_c = 2.0 * CRUSH_DAMPING_RATIO * (k_total * mass_kg).sqrt() / 4.0;
    let frame_k = FRAME_STIFFNESS_FACTOR * rail;
    let front_node_mass = mass_kg * FRONT_MASS_FRACTION / NODES_PER_SECTION as f64;
    let frame_c = 2.0 * FRAME_DAMPING_RATIO * (frame_k * front_node_mass).sqrt();
    (rail, shear, rail_c, frame_k, frame_c)
}

/// Elastic crush estimate (m) of the undamped crush zone at this closing speed.
fn crush_estimate(mass_kg: f64, closing_mps: f64) -> f64 {
    let (rail, shear, ..) = lattice_rates(mass_kg);
    let side_y = LATTICE_Y_M.1 - LATTICE_Y_M.0;
    let side_z = 2.0 * HALF_WIDTH_M;
    let cos2 = |side: f64| CRUSH_LEN_M * CRUSH_LEN_M / (CRUSH_LEN_M * CRUSH_LEN_M + side * side);
    let k_axial = 4.0 * rail + 2.0 * 2.0 * shear * (cos2(side_y) + cos2(side_z));
    closing_mps * (mass_kg / k_axial).sqrt()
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

/// A two-section box lattice (bumper ring, crush bay, cabin ring) flying at a rigid barrier.
fn impact_body(mass_kg: f64, closing_mps: f64) -> Body {
    let (rail_k, shear_k, rail_c, frame_k, frame_c) = lattice_rates(mass_kg);
    let materials = vec![
        material("crush_rail", rail_k, rail_c),
        material("crush_shear", shear_k, 0.0),
        material("frame", frame_k, frame_c),
    ];
    let front_mass = mass_kg * FRONT_MASS_FRACTION / NODES_PER_SECTION as f64;
    let cabin_mass = mass_kg * (1.0 - FRONT_MASS_FRACTION) / NODES_PER_SECTION as f64;
    let mut nodes = Vec::with_capacity(3 * NODES_PER_SECTION);
    // Sections: 0 bumper (x = 0), 1 cabin front (x = -crush), 2 cabin rear.
    for (s, x) in [0.0, -CRUSH_LEN_M, -CRUSH_LEN_M - CABIN_LEN_M]
        .into_iter()
        .enumerate()
    {
        for c in 0..NODES_PER_SECTION {
            let (y, z) = corner_yz(c);
            nodes.push(Node {
                id: node_id(s, c),
                pos: SimVec3::new(x, y, z),
                mass: if s == 0 { front_mass } else { cabin_mass / 2.0 },
            });
        }
    }
    let pos_of = |id: u32| nodes[(id - 1) as usize].pos;
    let mut beams = Vec::new();
    let mut beam = |a: u32, b: u32, material: &str| {
        beams.push(BodyBeam {
            a,
            b,
            material: material.to_string(),
            rest: (pos_of(a) - pos_of(b)).length(),
        });
    };
    for s in 0..3 {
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
    for s in 0..2 {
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
            velocity: SimVec3::new(closing_mps, 0.0, 0.0),
        }],
        wheels: Vec::new(),
        suspensions: Vec::new(),
        tyres: Vec::new(),
        controls: None,
        planes: vec![BodyPlane {
            point: SimVec3::new(IMPACT_GAP_M, 0.0, 0.0),
            normal: SimVec3::new(-1.0, 0.0, 0.0),
        }],
    }
}

fn impact_err(msg: impl fmt::Display) -> CrashRaceBridgeError {
    CrashRaceBridgeError::Impact(msg.to_string())
}

/// Result of one crash-sim impact run.
struct ImpactRun {
    substeps: u32,
    first_contact_s: f64,
    delta_v_mps: f64,
    measured_delta_v_mps: f64,
    peak_g: f64,
    peak_time_s: f64,
    max_crush_m: f64,
    max_beam_strain: f64,
    rebound_speed_mps: f64,
    state_hash: u64,
}

fn simulate_impact(mass_kg: f64, closing_mps: f64) -> BridgeResult<ImpactRun> {
    let estimate = crush_estimate(mass_kg, closing_mps);
    let capacity = CRUSH_CAPACITY_FRACTION * CRUSH_LEN_M;
    if !estimate.is_finite() || estimate > capacity {
        return Err(invalid(format!(
            "impact at {closing_mps:.3} m/s would bottom out the crush zone ({estimate:.3} m > {capacity:.3} m)"
        )));
    }
    let body = impact_body(mass_kg, closing_mps);
    let built = body.build();
    let substeps = (MIN_SUBSTEPS..=MAX_SUBSTEPS)
        .find(|&s| body_step_error(IMPACT_DT_S / f64::from(s), &built.beams, &built.mass).is_none())
        .ok_or_else(|| impact_err("no stable impact substep count"))?;
    let cfg = SimConfig {
        duration: IMPACT_STEPS as f64 * IMPACT_DT_S,
        dt: IMPACT_DT_S,
        substeps,
        drop_height: 0.0,
        tilt: false,
        edge: 1.0,
        gravity: 0.0,
    };
    let mut sim = Sim::from_body(cfg, &body).map_err(impact_err)?;
    if sim.first_contact_s.is_some() {
        return Err(impact_err("the vehicle starts in contact with the barrier"));
    }
    let cabin = NODES_PER_SECTION..sim.pos.len();
    let mut hasher = Hasher::new();
    let mut cabin_vx = Vec::with_capacity(IMPACT_STEPS + 1);
    let mut max_crush = 0.0_f64;
    let mut max_strain = 0.0_f64;
    for step in 0..=IMPACT_STEPS {
        if step > 0 {
            sim.advance();
            sim.check()
                .map_err(|e| impact_err(format!("unstable at step {step}: {e}")))?;
        }
        hasher.write_u64(step as u64);
        for (p, v) in sim.pos.iter().zip(&sim.vel) {
            hasher
                .write_slice_f64(&[p.x, p.y, p.z, v.x, v.y, v.z])
                .map_err(|e| impact_err(format!("state hash at step {step}: {e}")))?;
        }
        let (mut m, mut mv) = (0.0, 0.0);
        for i in cabin.clone() {
            m += sim.mass[i];
            mv += sim.mass[i] * sim.vel[i].x;
        }
        let centroid_x = |section: usize| {
            let base = section * NODES_PER_SECTION;
            sim.pos[base..base + NODES_PER_SECTION]
                .iter()
                .map(|p| p.x)
                .sum::<f64>()
                / NODES_PER_SECTION as f64
        };
        let crush = CRUSH_LEN_M - (centroid_x(0) - centroid_x(1));
        let (_, strain) = sim.total_energy_and_strain();
        let vx = mv / m;
        if !(vx.is_finite() && crush.is_finite() && strain.is_finite()) {
            return Err(impact_err(format!("non-finite telemetry at step {step}")));
        }
        cabin_vx.push(vx);
        max_crush = max_crush.max(crush);
        max_strain = max_strain.max(strain);
    }
    let first_contact_s = sim
        .first_contact_s
        .ok_or_else(|| impact_err("the vehicle never reached the barrier"))?;

    let mut ax = Vec::with_capacity(cabin_vx.len());
    ax.push(0.0);
    ax.extend(cabin_vx.windows(2).map(|w| (w[1] - w[0]) / IMPACT_DT_S));
    let perr = |e: pulse::PulseError| impact_err(format!("pulse: {e}"));
    let ax60 = pulse::cfc_filter(&ax, IMPACT_DT_S, IMPACT_CFC).map_err(perr)?;
    let delta_v_mps = -pulse::delta_v(&ax60, IMPACT_DT_S).map_err(perr)?;
    let (pk, peak_time_s) = pulse::peak(&ax60, IMPACT_DT_S).map_err(perr)?;
    let final_vx = cabin_vx.last().copied().unwrap_or(closing_mps);
    let run = ImpactRun {
        substeps,
        first_contact_s,
        delta_v_mps,
        measured_delta_v_mps: closing_mps - final_vx,
        peak_g: (-pk).max(0.0) / STANDARD_G,
        peak_time_s,
        max_crush_m: max_crush.max(0.0),
        max_beam_strain: max_strain,
        rebound_speed_mps: (-final_vx).max(0.0),
        state_hash: hasher.finish(),
    };
    let fin = [
        run.delta_v_mps,
        run.peak_g,
        run.peak_time_s,
        run.measured_delta_v_mps,
    ];
    if fin.iter().any(|v| !v.is_finite()) {
        return Err(impact_err("non-finite pulse metric"));
    }
    if run.measured_delta_v_mps <= 0.0 {
        return Err(impact_err("the barrier did not slow the vehicle"));
    }
    Ok(run)
}

// ------------------------------------------------------------------ race simulation

#[derive(Debug, Clone, Copy, PartialEq)]
enum EventKind {
    /// Crossing of lap-timer checkpoint `cp`; `last` is the chequered flag.
    Line { cp: u32, last: bool },
    /// Scripted incident `index` into `spec.incidents`.
    Incident(usize),
}

#[derive(Debug, Clone, Copy)]
struct Event {
    s: f64,
    kind: EventKind,
}

struct CarState {
    id: u32,
    pace: f64,
    mass_kg: f64,
    grid_position: u32,
    entity: u64,
    s: f64,
    status: Status,
    timer: LapTimer,
    events: VecDeque<Event>,
    frozen_until: f64,
    start_line_ms: Option<u64>,
    speed: f64,
}

impl CarState {
    fn racing(&self) -> bool {
        self.status == Status::Racing
    }

    fn laps_done(&self) -> u32 {
        self.timer.laps().len() as u32
    }

    fn entrant(&self, course: &Course, elapsed_ms: u64) -> Entrant {
        let laps_done = self.laps_done();
        let progress = if self.start_line_ms.is_some() && self.racing() {
            ((self.s - f64::from(laps_done) * course.length) / course.length)
                .clamp(0.0, 1.0 - f64::EPSILON)
        } else {
            0.0
        };
        Entrant {
            id: self.id,
            laps_done,
            lap_progress: progress,
            elapsed_ms,
            status: self.status,
        }
    }
}

/// One car in one telemetry frame.
#[derive(Debug, Clone, PartialEq)]
struct CarFrame {
    id: u32,
    laps_done: u32,
    progress: f64,
    speed: f64,
    x: f64,
    z: f64,
    status: &'static str,
    position: u32,
}

#[derive(Debug, Clone, PartialEq)]
struct TelemetryFrame {
    tick: u64,
    t: f64,
    checksum: u64,
    leader: u32,
    position_changes: usize,
    cars: Vec<CarFrame>,
}

/// Everything one race run produces before artifacts are built.
struct RaceOutcome {
    grid: Vec<GridEntry>,
    ticks: u64,
    frames: Vec<TelemetryFrame>,
    incidents: Vec<ImpactTelemetry>,
    cars: Vec<CarResult>,
    standings: Vec<StandingRow>,
    fastest_lap: Option<(u32, u64)>,
    championship: Vec<(u32, u32)>,
    ratings: Vec<RatingRow>,
    runtime_checksum: u64,
}

fn status_str(s: Status) -> &'static str {
    match s {
        Status::Racing => "racing",
        Status::Finished { .. } => "finished",
        Status::Dnf { .. } => "dnf",
        Status::Dsq => "dsq",
    }
}

fn build_events(spec: &CrashRaceBridgeSpec, course: &Course, car_id: u32) -> VecDeque<Event> {
    let l = course.length;
    let mut ev = Vec::new();
    for lap in 0..spec.laps {
        let base = f64::from(lap) * l;
        ev.push(Event {
            s: base,
            kind: EventKind::Line { cp: 0, last: false },
        });
        for (j, &c) in course.cp_s.iter().enumerate() {
            ev.push(Event {
                s: base + c,
                kind: EventKind::Line {
                    cp: j as u32 + 1,
                    last: false,
                },
            });
        }
    }
    ev.push(Event {
        s: f64::from(spec.laps) * l,
        kind: EventKind::Line { cp: 0, last: true },
    });
    for (i, inc) in spec.incidents.iter().enumerate() {
        if inc.car_id == car_id {
            ev.push(Event {
                s: (f64::from(inc.lap - 1) + inc.lap_fraction) * l,
                kind: EventKind::Incident(i),
            });
        }
    }
    // Stable: at equal arc length a line crossing stays ahead of an incident.
    ev.sort_by(|a, b| a.s.total_cmp(&b.s));
    ev.into()
}

/// Runs one complete race from scratch.
fn run_race(
    spec: &CrashRaceBridgeSpec,
    track: &Track,
    course: &Course,
) -> BridgeResult<RaceOutcome> {
    // ---- starting grid
    let quali: Vec<QualiEntry> = spec
        .cars
        .iter()
        .map(|c| QualiEntry {
            car_id: c.car_id,
            best_lap_ms: c.quali_best_ms,
            set_at_ms: 0,
        })
        .collect();
    let layout = GridLayout {
        columns: spec.grid_columns,
        ..GridLayout::default()
    };
    let slots = start_grid::build_grid(&quali, &layout).map_err(race_err)?;
    let grid: Vec<GridEntry> = slots
        .iter()
        .map(|g| GridEntry {
            position: g.position,
            car_id: g.car_id,
            row: g.row,
            column: g.column,
            offset_m: [f64::from(g.offset[0]), f64::from(g.offset[1])],
        })
        .collect();
    let deepest = grid.iter().map(|g| g.offset_m[1]).fold(0.0, f64::max);
    if track.grid + deepest >= course.length {
        return Err(invalid(format!(
            "grid distance {} + slot offset {deepest} reaches past a whole lap ({:.3} m)",
            track.grid, course.length
        )));
    }

    // ---- game runtime: one entity per car, no gravity (the cars stay on the ground plane)
    let mut runtime = GameRuntime::new(NavGrid::new(1, 1, 1.0));
    runtime.gravity_mps2 = 0.0;
    let timer_cfg = LapTimerConfig {
        checkpoint_count: course.cp_s.len() as u32 + 1,
        min_lap_ms: MIN_LAP_MS,
    };
    let mut cars: Vec<CarState> = Vec::with_capacity(spec.cars.len());
    let mut by_id: Vec<&CarSpec> = spec.cars.iter().collect();
    by_id.sort_by_key(|c| c.car_id);
    for c in by_id {
        let slot = grid
            .iter()
            .find(|g| g.car_id == c.car_id)
            .ok_or_else(|| race_err(format!("car {} missing from the grid", c.car_id)))?;
        let s0 = -(track.grid + slot.offset_m[1]);
        let (p, _) = course.sample(s0);
        let entity = runtime.spawn_entity(
            format!("car_{}", c.car_id),
            [p[0], 0.0, p[1]],
            [0.0; 3],
            c.mass_kg,
            0.0,
            None,
        );
        cars.push(CarState {
            id: c.car_id,
            pace: c.pace,
            mass_kg: c.mass_kg,
            grid_position: slot.position,
            entity,
            s: s0,
            status: Status::Racing,
            timer: LapTimer::new(timer_cfg).map_err(race_err)?,
            events: build_events(spec, course, c.car_id),
            frozen_until: 0.0,
            start_line_ms: None,
            speed: 0.0,
        });
    }

    let dt = 1.0 / f64::from(spec.tick_hz);
    let lap_ref_ms = ms_of(course.ideal_lap_s).max(1);
    let max_ticks = spec.max_ticks();
    let stride = u64::from(spec.frame_stride);
    let mut frames: Vec<TelemetryFrame> = Vec::new();
    let mut incidents: Vec<ImpactTelemetry> = Vec::new();
    let mut prev_standings: Vec<Standing> = Vec::new();
    let mut ticks = 0u64;

    let capture = |tick: u64,
                   t: f64,
                   cars: &[CarState],
                   runtime: &GameRuntime,
                   prev: &mut Vec<Standing>|
     -> BridgeResult<TelemetryFrame> {
        let elapsed = ms_of(t);
        let entrants: Vec<Entrant> = cars.iter().map(|c| c.entrant(course, elapsed)).collect();
        let st = standings::compute(&entrants, spec.laps, lap_ref_ms).map_err(race_err)?;
        let changes = standings::position_changes(prev, &st).len();
        let pos_of = |id: u32| st.iter().find(|s| s.id == id).map_or(0, |s| s.position);
        let car_frames = cars
            .iter()
            .zip(&entrants)
            .map(|(c, e)| {
                let ent = &runtime.entities[&c.entity];
                CarFrame {
                    id: c.id,
                    laps_done: e.laps_done,
                    progress: e.lap_progress,
                    speed: c.speed,
                    x: ent.pos[0],
                    z: ent.pos[2],
                    status: status_str(c.status),
                    position: pos_of(c.id),
                }
            })
            .collect();
        let frame = TelemetryFrame {
            tick,
            t,
            checksum: runtime.state_checksum(),
            leader: st.first().map_or(0, |s| s.id),
            position_changes: changes,
            cars: car_frames,
        };
        *prev = st;
        Ok(frame)
    };
    frames.push(capture(0, 0.0, &cars, &runtime, &mut prev_standings)?);

    let mut finished = false;
    while ticks < max_ticks {
        let t0 = ticks as f64 * dt;
        let t1 = (ticks + 1) as f64 * dt;
        for car in cars.iter_mut() {
            car.speed = 0.0;
            let mut ta = t0.max(car.frozen_until);
            while ta < t1 && car.racing() {
                let (_, vp) = course.sample(car.s);
                let v = vp * car.pace;
                let s_end = car.s + v * (t1 - ta);
                let next = car.events.front().copied();
                match next {
                    Some(ev) if ev.s <= s_end => {
                        car.events.pop_front();
                        let tc = ta + ((ev.s - car.s) / v).max(0.0);
                        car.s = ev.s;
                        ta = tc;
                        match ev.kind {
                            EventKind::Line { cp, last } => {
                                let ms = ms_of(tc);
                                let out = car.timer.cross(cp, ms).map_err(race_err)?;
                                if cp == 0 && car.start_line_ms.is_none() {
                                    car.start_line_ms = Some(ms);
                                }
                                if last {
                                    if !matches!(out, CrossEvent::LapComplete { .. }) {
                                        return Err(race_err(format!(
                                            "car {} took the flag without completing a lap",
                                            car.id
                                        )));
                                    }
                                    car.status = Status::Finished { total_ms: ms };
                                }
                            }
                            EventKind::Incident(i) => {
                                let inc = &spec.incidents[i];
                                let closing = v * inc.glance_deg.to_radians().sin();
                                let run = simulate_impact(car.mass_kg, closing)?;
                                let retired = run.max_crush_m >= spec.dnf_crush_m;
                                let time_loss_s = if retired {
                                    0.0
                                } else {
                                    spec.recovery_s + run.measured_delta_v_mps / spec.a_accel
                                };
                                let (pos, _) = course.sample(car.s);
                                let at_ms = ms_of(tc);
                                incidents.push(ImpactTelemetry {
                                    car_id: car.id,
                                    lap: inc.lap,
                                    lap_fraction: inc.lap_fraction,
                                    glance_deg: inc.glance_deg,
                                    at_ms,
                                    position: pos,
                                    impact_speed_mps: v,
                                    closing_speed_mps: closing,
                                    substeps: run.substeps,
                                    first_contact_s: run.first_contact_s,
                                    delta_v_mps: run.delta_v_mps,
                                    measured_delta_v_mps: run.measured_delta_v_mps,
                                    peak_g: run.peak_g,
                                    peak_time_s: run.peak_time_s,
                                    max_crush_m: run.max_crush_m,
                                    max_beam_strain: run.max_beam_strain,
                                    rebound_speed_mps: run.rebound_speed_mps,
                                    state_hash: run.state_hash,
                                    retired,
                                    time_loss_s,
                                });
                                if retired {
                                    car.status = Status::Dnf { at_ms };
                                } else {
                                    car.frozen_until = tc + time_loss_s;
                                    ta = ta.max(car.frozen_until);
                                }
                            }
                        }
                    }
                    _ => {
                        car.s = s_end;
                        car.speed = v;
                        ta = t1;
                    }
                }
            }
            // Drive the runtime entity so that its fixed step lands on the centreline.
            let (p, _) = course.sample(car.s);
            let ent = runtime
                .entities
                .get_mut(&car.entity)
                .ok_or_else(|| CrashRaceBridgeError::Runtime("car entity vanished".into()))?;
            ent.vel = [(p[0] - ent.pos[0]) / dt, 0.0, (p[1] - ent.pos[2]) / dt];
        }
        runtime.step_fixed(dt);
        ticks += 1;
        if runtime.tick != ticks {
            return Err(CrashRaceBridgeError::Runtime(format!(
                "runtime tick {} != scheduled tick {ticks}",
                runtime.tick
            )));
        }
        for car in &cars {
            let (p, _) = course.sample(car.s);
            let ent = &runtime.entities[&car.entity];
            let err = (ent.pos[0] - p[0]).hypot(ent.pos[2] - p[1]) + ent.pos[1].abs();
            if !err.is_finite() || err > RUNTIME_POS_TOL * (1.0 + p[0].abs() + p[1].abs()) {
                return Err(CrashRaceBridgeError::Runtime(format!(
                    "car {} entity is {err:e} m off its scheduled position at tick {ticks}",
                    car.id
                )));
            }
        }
        finished = cars.iter().all(|c| !c.racing());
        if finished || ticks.is_multiple_of(stride) {
            frames.push(capture(ticks, t1, &cars, &runtime, &mut prev_standings)?);
        }
        if finished {
            break;
        }
    }
    if !finished {
        return Err(race_err(format!(
            "race not over within max_race_s = {} s",
            spec.max_race_s
        )));
    }

    // ---- final classification
    let end_ms = ms_of(ticks as f64 * dt);
    let entrants: Vec<Entrant> = cars.iter().map(|c| c.entrant(course, end_ms)).collect();
    let final_st = standings::compute(&entrants, spec.laps, lap_ref_ms).map_err(race_err)?;

    let mut results = Vec::with_capacity(cars.len());
    let mut fastest: Option<(u64, u32)> = None;
    for car in &cars {
        let laps = car.timer.laps();
        let (status, time_ms) = match car.status {
            Status::Finished { total_ms } => ("finished", total_ms),
            Status::Dnf { at_ms } => ("dnf", at_ms),
            other => {
                return Err(race_err(format!(
                    "car {} ended the race {}",
                    car.id,
                    status_str(other)
                )));
            }
        };
        if status == "finished" {
            let lap_sum: u64 = laps.iter().map(|l| l.total_ms).sum();
            let start = car.start_line_ms.unwrap_or(0);
            if laps.len() != spec.laps as usize || start + lap_sum != time_ms {
                return Err(race_err(format!(
                    "car {} lap invariant broken: {} laps, start {start} + laps {lap_sum} != {time_ms}",
                    car.id,
                    laps.len()
                )));
            }
        }
        if let Some(best) = car.timer.best_lap() {
            let cand = (best.total_ms, car.id);
            if fastest.is_none_or(|f| cand < f) {
                fastest = Some(cand);
            }
        }
        results.push(CarResult {
            car_id: car.id,
            grid_position: car.grid_position,
            status,
            time_ms,
            start_line_ms: car.start_line_ms,
            laps_ms: laps.iter().map(|l| l.total_ms).collect(),
            sectors_ms: laps.iter().map(|l| l.sector_ms.clone()).collect(),
            best_lap_ms: car.timer.best_lap().map(|l| l.total_ms),
            theoretical_best_ms: car.timer.theoretical_best(),
            distance_m: car.s.max(0.0),
        });
    }

    // ---- points, championship and ratings
    let table = PointsTable::standard();
    let mut finishes = Vec::with_capacity(final_st.len());
    let mut order = Vec::new();
    let mut dnf = Vec::new();
    for st in &final_st {
        let car = cars
            .iter()
            .find(|c| c.id == st.id)
            .ok_or_else(|| race_err("standing for an unknown car"))?;
        let classified = matches!(car.status, Status::Finished { .. });
        if classified {
            order.push(st.id);
        } else {
            dnf.push(st.id);
        }
        finishes.push(Finish {
            driver_id: st.id,
            position: classified.then_some(order.len() as u32),
            fastest_lap: fastest.is_some_and(|(_, id)| id == st.id),
        });
    }
    let awards = race_points::award(&table, &finishes).map_err(race_err)?;
    let mut championship = Championship::new();
    championship.add_race(&table, &finishes).map_err(race_err)?;
    let standings_rows: Vec<StandingRow> = final_st
        .iter()
        .map(|s| StandingRow {
            position: s.position,
            car_id: s.id,
            gap_to_leader_ms: s.gap_to_leader_ms,
            gap_ahead_ms: s.gap_ahead_ms,
            laps_behind: s.laps_behind,
            classified: order.contains(&s.id),
            points: awards
                .iter()
                .find(|a| a.driver_id == s.id)
                .map_or(0, |a| a.points),
        })
        .collect();

    let mut ratings = RatingTable::new(RatingConfig::default()).map_err(race_err)?;
    let before: BTreeMap<u32, f64> = cars
        .iter()
        .map(|c| (c.id, ratings.rating_of(c.id)))
        .collect();
    let deltas = ratings
        .record_race(&RaceResult::new(order, dnf))
        .map_err(race_err)?;
    let rating_rows = cars
        .iter()
        .map(|c| RatingRow {
            car_id: c.id,
            before: before[&c.id],
            after: ratings.rating_of(c.id),
            delta: deltas.get(&c.id).copied().unwrap_or(0.0),
        })
        .collect();

    Ok(RaceOutcome {
        grid,
        ticks,
        frames,
        incidents,
        cars: results,
        standings: standings_rows,
        fastest_lap: fastest.map(|(ms, id)| (id, ms)),
        championship: championship.standings(),
        ratings: rating_rows,
        runtime_checksum: runtime.state_checksum(),
    })
}

// ------------------------------------------------------------------ JSON

/// Fixed-decimal number; `-0` is written as `0`, non-finite as `null`.
fn fx(v: f64, decimals: usize) -> String {
    if !v.is_finite() {
        return "null".to_string();
    }
    let s = format!("{v:.decimals$}");
    if s.starts_with('-') && s[1..].bytes().all(|b| b == b'0' || b == b'.') {
        s[1..].to_string()
    } else {
        s
    }
}

fn opt_u64(v: Option<u64>) -> String {
    v.map_or_else(|| "null".to_string(), |v| v.to_string())
}

fn opt_i64(v: Option<i64>) -> String {
    v.map_or_else(|| "null".to_string(), |v| v.to_string())
}

fn join<T>(items: &[T], f: impl Fn(&T) -> String) -> String {
    items.iter().map(f).collect::<Vec<_>>().join(", ")
}

fn telemetry_json(spec: &CrashRaceBridgeSpec, track: &TrackSummary, r: &RaceOutcome) -> String {
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_quoted(TELEMETRY_SCHEMA));
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let _ = writeln!(
        o,
        "  \"race\": {{\"laps\": {}, \"tick_hz\": {}, \"frame_stride\": {}, \"ticks\": {}, \"frames\": {}, \"mu\": {}, \"a_accel\": {}, \"a_brake\": {}, \"v_max\": {}, \"dnf_crush_m\": {}, \"recovery_s\": {}, \"runtime_checksum\": \"{:016x}\"}},",
        spec.laps,
        spec.tick_hz,
        spec.frame_stride,
        r.ticks,
        r.frames.len(),
        fx(spec.mu, 6),
        fx(spec.a_accel, 6),
        fx(spec.a_brake, 6),
        fx(spec.v_max, 6),
        fx(spec.dnf_crush_m, 6),
        fx(spec.recovery_s, 6),
        r.runtime_checksum
    );
    let _ = writeln!(
        o,
        "  \"track\": {{\"points\": {}, \"length_m\": {}, \"checkpoints_m\": [{}], \"min_speed_mps\": {}, \"max_speed_mps\": {}, \"max_abs_curvature\": {}, \"ideal_lap_ms\": {}}},",
        track.point_count,
        fx(track.length_m, 4),
        join(&track.checkpoint_s_m, |v| fx(*v, 4)),
        fx(track.min_speed_mps, 4),
        fx(track.max_speed_mps, 4),
        fx(track.max_abs_curvature, 6),
        track.ideal_lap_ms
    );
    let _ = writeln!(
        o,
        "  \"grid\": [{}],",
        join(&r.grid, |g| format!(
            "{{\"position\": {}, \"car\": {}, \"row\": {}, \"column\": {}, \"offset_m\": [{}, {}]}}",
            g.position,
            g.car_id,
            g.row,
            g.column,
            fx(g.offset_m[0], 3),
            fx(g.offset_m[1], 3)
        ))
    );
    o.push_str("  \"incidents\": [\n");
    let incidents: Vec<String> = r
        .incidents
        .iter()
        .map(|i| {
            format!(
                "    {{\"car\": {}, \"lap\": {}, \"lap_fraction\": {}, \"glance_deg\": {}, \"at_ms\": {}, \"position\": [{}, {}], \"impact_speed_mps\": {}, \"closing_speed_mps\": {}, \"substeps\": {}, \"first_contact_s\": {}, \"delta_v_mps\": {}, \"measured_delta_v_mps\": {}, \"peak_g\": {}, \"peak_time_s\": {}, \"max_crush_m\": {}, \"max_beam_strain\": {}, \"rebound_speed_mps\": {}, \"state_hash\": \"{:016x}\", \"retired\": {}, \"time_loss_s\": {}}}",
                i.car_id,
                i.lap,
                fx(i.lap_fraction, 6),
                fx(i.glance_deg, 4),
                i.at_ms,
                fx(i.position[0], 3),
                fx(i.position[1], 3),
                fx(i.impact_speed_mps, 6),
                fx(i.closing_speed_mps, 6),
                i.substeps,
                fx(i.first_contact_s, 6),
                fx(i.delta_v_mps, 6),
                fx(i.measured_delta_v_mps, 6),
                fx(i.peak_g, 6),
                fx(i.peak_time_s, 6),
                fx(i.max_crush_m, 6),
                fx(i.max_beam_strain, 6),
                fx(i.rebound_speed_mps, 6),
                i.state_hash,
                i.retired,
                fx(i.time_loss_s, 6)
            )
        })
        .collect();
    o.push_str(&incidents.join(",\n"));
    o.push_str(if incidents.is_empty() {
        "  ],\n"
    } else {
        "\n  ],\n"
    });
    o.push_str("  \"cars\": [\n");
    let cars: Vec<String> = r
        .cars
        .iter()
        .map(|c| {
            format!(
                "    {{\"car\": {}, \"grid\": {}, \"status\": {}, \"time_ms\": {}, \"start_line_ms\": {}, \"laps_ms\": [{}], \"sectors_ms\": [{}], \"best_lap_ms\": {}, \"theoretical_best_ms\": {}, \"distance_m\": {}}}",
                c.car_id,
                c.grid_position,
                json_quoted(c.status),
                c.time_ms,
                opt_u64(c.start_line_ms),
                join(&c.laps_ms, u64::to_string),
                join(&c.sectors_ms, |l| format!("[{}]", join(l, u64::to_string))),
                opt_u64(c.best_lap_ms),
                opt_u64(c.theoretical_best_ms),
                fx(c.distance_m, 3)
            )
        })
        .collect();
    o.push_str(&cars.join(",\n"));
    o.push_str("\n  ],\n");
    o.push_str("  \"standings\": [\n");
    let rows: Vec<String> = r
        .standings
        .iter()
        .map(|s| {
            format!(
                "    {{\"position\": {}, \"car\": {}, \"classified\": {}, \"gap_to_leader_ms\": {}, \"gap_ahead_ms\": {}, \"laps_behind\": {}, \"points\": {}}}",
                s.position,
                s.car_id,
                s.classified,
                opt_i64(s.gap_to_leader_ms),
                opt_i64(s.gap_ahead_ms),
                s.laps_behind,
                s.points
            )
        })
        .collect();
    o.push_str(&rows.join(",\n"));
    o.push_str("\n  ],\n");
    let _ = writeln!(
        o,
        "  \"fastest_lap\": {},",
        r.fastest_lap.map_or_else(
            || "null".to_string(),
            |(id, ms)| format!("{{\"car\": {id}, \"ms\": {ms}}}")
        )
    );
    let _ = writeln!(
        o,
        "  \"championship\": [{}],",
        join(&r.championship, |(id, p)| format!(
            "{{\"car\": {id}, \"points\": {p}}}"
        ))
    );
    let _ = writeln!(
        o,
        "  \"ratings\": [{}],",
        join(&r.ratings, |x| format!(
            "{{\"car\": {}, \"before\": {}, \"after\": {}, \"delta\": {}}}",
            x.car_id,
            fx(x.before, 6),
            fx(x.after, 6),
            fx(x.delta, 6)
        ))
    );
    o.push_str("  \"frames\": [\n");
    let frames: Vec<String> = r
        .frames
        .iter()
        .map(|f| {
            format!(
                "    {{\"tick\": {}, \"t\": {}, \"checksum\": \"{:016x}\", \"leader\": {}, \"position_changes\": {}, \"cars\": [{}]}}",
                f.tick,
                fx(f.t, 6),
                f.checksum,
                f.leader,
                f.position_changes,
                join(&f.cars, |c| format!(
                    "[{}, {}, {}, {}, {}, {}, {}, {}]",
                    c.id,
                    c.position,
                    c.laps_done,
                    fx(c.progress, 6),
                    fx(c.speed, 4),
                    fx(c.x, 3),
                    fx(c.z, 3),
                    json_quoted(c.status)
                ))
            )
        })
        .collect();
    o.push_str(&frames.join(",\n"));
    o.push_str("\n  ],\n");
    o.push_str(
        "  \"frame_columns\": [\"car\", \"position\", \"laps_done\", \"lap_progress\", \"speed_mps\", \"x\", \"z\", \"status\"]\n",
    );
    o.push_str("}\n");
    o
}

fn manifest_json(
    spec: &CrashRaceBridgeSpec,
    r: &RaceOutcome,
    entries: &[(&'static str, &'static str, AssetKind, &[u8])],
) -> String {
    let prefix = bridge_uri_prefix(&spec.name);
    let winner = r
        .standings
        .iter()
        .find(|s| s.classified && s.position == 1)
        .map_or_else(|| "null".to_string(), |s| s.car_id.to_string());
    let classified = r.standings.iter().filter(|s| s.classified).count();
    let mut o = String::from("{\n");
    let _ = writeln!(o, "  \"schema\": {},", json_quoted(MANIFEST_SCHEMA));
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let _ = writeln!(o, "  \"tool\": {},", json_quoted(BRIDGE_TOOL_NAME));
    let _ = writeln!(
        o,
        "  \"tool_version\": {},",
        json_quoted(BRIDGE_TOOL_VERSION)
    );
    let _ = writeln!(
        o,
        "  \"race\": {{\"laps\": {}, \"cars\": {}, \"classified\": {classified}, \"retired\": {}, \"winner\": {winner}, \"incidents\": {}, \"runtime_checksum\": \"{:016x}\"}},",
        spec.laps,
        r.cars.len(),
        r.cars.len() - classified,
        r.incidents.len(),
        r.runtime_checksum
    );
    let files: Vec<String> = entries
        .iter()
        .map(|&(role, file, kind, bytes)| {
            format!(
                "    {{\"role\": {}, \"file\": {}, \"uri\": {}, \"kind\": {}, \"bytes\": {}, \"sha256\": {}}}",
                json_quoted(role),
                json_quoted(file),
                json_quoted(&format!("{prefix}/{file}")),
                json_quoted(&format!("{kind:?}")),
                bytes.len(),
                json_quoted(&sha256_hex(bytes))
            )
        })
        .collect();
    o.push_str("  \"files\": [\n");
    o.push_str(&files.join(",\n"));
    o.push_str("\n  ]\n}\n");
    o
}

// ------------------------------------------------------------------ summary image

const PALETTE: [[u8; 4]; 8] = [
    [214, 39, 40, 255],
    [31, 119, 180, 255],
    [44, 160, 44, 255],
    [255, 127, 14, 255],
    [148, 103, 189, 255],
    [140, 86, 75, 255],
    [227, 119, 194, 255],
    [23, 190, 207, 255],
];

struct Canvas {
    w: i64,
    h: i64,
    px: Vec<u8>,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w: i64::from(w),
            h: i64::from(h),
            px: [246u8, 246, 242, 255].repeat(w as usize * h as usize),
        }
    }

    fn put(&mut self, x: i64, y: i64, c: [u8; 4]) {
        if (0..self.w).contains(&x) && (0..self.h).contains(&y) {
            let i = ((y * self.w + x) * 4) as usize;
            self.px[i..i + 4].copy_from_slice(&c);
        }
    }

    fn dot(&mut self, x: i64, y: i64, r: i64, c: [u8; 4]) {
        for dy in -r..=r {
            for dx in -r..=r {
                self.put(x + dx, y + dy, c);
            }
        }
    }

    fn rect(&mut self, x0: i64, y0: i64, x1: i64, y1: i64, c: [u8; 4]) {
        for y in y0..y1 {
            for x in x0..x1 {
                self.put(x, y, c);
            }
        }
    }

    fn line(&mut self, (mut x0, mut y0): (i64, i64), (x1, y1): (i64, i64), r: i64, c: [u8; 4]) {
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.dot(x0, y0, r, c);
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
}

fn speed_color(t: f64) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    let lerp = |a: f64, b: f64| (a + (b - a) * t).round() as u8;
    [lerp(40.0, 220.0), lerp(90.0, 40.0), lerp(200.0, 30.0), 255]
}

/// Track map (left) and points standings (right) as RGBA.
fn render_summary(spec: &CrashRaceBridgeSpec, course: &Course, r: &RaceOutcome) -> Vec<u8> {
    const MARGIN: i64 = 16;
    let mut cv = Canvas::new(spec.plot_width, spec.plot_height);
    let (w, h) = (cv.w, cv.h);
    let map_w = (w * 3 / 5).max(2 * MARGIN + 1);

    // ---- track map: uniform scale, z grows down the image.
    let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for p in &course.pts {
        for k in 0..2 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let span = [(hi[0] - lo[0]).max(1e-9), (hi[1] - lo[1]).max(1e-9)];
    let avail = [(map_w - 2 * MARGIN) as f64, (h - 2 * MARGIN) as f64];
    let scale = (avail[0] / span[0]).min(avail[1] / span[1]);
    let off = [
        MARGIN as f64 + (avail[0] - span[0] * scale) / 2.0,
        MARGIN as f64 + (avail[1] - span[1] * scale) / 2.0,
    ];
    let to_px = |p: [f64; 2]| -> (i64, i64) {
        (
            (off[0] + (p[0] - lo[0]) * scale).round() as i64,
            (off[1] + (hi[1] - p[1]) * scale).round() as i64,
        )
    };
    let (vmin, vmax) = course
        .speed
        .iter()
        .fold((f64::INFINITY, 0.0_f64), |(a, b), &v| (a.min(v), b.max(v)));
    let vspan = (vmax - vmin).max(1e-9);
    let n = course.pts.len();
    for i in 0..n {
        let j = (i + 1) % n;
        let v = 0.5 * (course.speed[i] + course.speed[j]);
        cv.line(
            to_px(course.pts[i]),
            to_px(course.pts[j]),
            1,
            speed_color((v - vmin) / vspan),
        );
    }
    // Start line (black) and checkpoints (dark grey) as squares on the centreline.
    let (sx, sy) = to_px(course.pts[0]);
    cv.dot(sx, sy, 4, [10, 10, 10, 255]);
    for &c in &course.cp_s {
        let (p, _) = course.sample(c);
        let (x, y) = to_px(p);
        cv.dot(x, y, 3, [90, 90, 90, 255]);
    }
    // Incidents: crosses, red when the car retired, orange otherwise.
    for inc in &r.incidents {
        let (x, y) = to_px(inc.position);
        let c = if inc.retired {
            [200, 0, 0, 255]
        } else {
            [255, 150, 0, 255]
        };
        for d in -6..=6 {
            cv.dot(x + d, y + d, 0, c);
            cv.dot(x + d, y - d, 0, c);
        }
    }

    // ---- standings: one bar per classified position, length by points; DNF rows grey.
    let x0 = map_w + MARGIN;
    let x1 = (w - MARGIN).max(x0 + 1);
    cv.rect(map_w, MARGIN, map_w + 1, h - MARGIN, [200, 200, 196, 255]);
    let rows = r.standings.len().max(1) as i64;
    let row_h = ((h - 2 * MARGIN) / rows).max(2);
    let max_pts = r
        .standings
        .iter()
        .map(|s| s.points)
        .max()
        .unwrap_or(0)
        .max(1);
    for (k, s) in r.standings.iter().enumerate() {
        let y = MARGIN + k as i64 * row_h;
        let color = PALETTE[r
            .grid
            .iter()
            .position(|g| g.car_id == s.car_id)
            .unwrap_or(k)
            % PALETTE.len()];
        cv.rect(x0, y + 1, x0 + 8, y + row_h - 1, color);
        let bar_x = x0 + 12;
        let full = (x1 - bar_x).max(1);
        let len = if s.classified {
            (full * i64::from(s.points) / i64::from(max_pts)).max(3)
        } else {
            3
        };
        let bar_c = if s.classified {
            color
        } else {
            [160, 160, 160, 255]
        };
        cv.rect(bar_x, y + 2, bar_x + len, y + row_h - 2, bar_c);
    }
    cv.px
}

// ------------------------------------------------------------------ file system

fn io_err(path: &Path, e: std::io::Error) -> CrashRaceBridgeError {
    CrashRaceBridgeError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> CrashRaceBridgeError {
    CrashRaceBridgeError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Refuses an empty, non-UTF-8, `..`-containing or control-character output path, then
/// rebuilds it from its components (dropping trailing `/` and `/.`, which would make
/// `lstat` resolve a final symlink).
fn validate_out_dir(out_dir: &Path) -> BridgeResult<PathBuf> {
    let Some(text) = out_dir.to_str() else {
        return Err(CrashRaceBridgeError::InvalidPath(
            "output directory is not valid UTF-8".into(),
        ));
    };
    if text.is_empty() {
        return Err(CrashRaceBridgeError::InvalidPath(
            "output directory is empty".into(),
        ));
    }
    if text.chars().any(char::is_control) {
        return Err(CrashRaceBridgeError::InvalidPath(format!(
            "output directory {text:?} contains control characters"
        )));
    }
    if out_dir.components().any(|c| c == Component::ParentDir) {
        return Err(CrashRaceBridgeError::InvalidPath(format!(
            "output directory {text:?} must not contain '..'"
        )));
    }
    let normalized: PathBuf = out_dir.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(CrashRaceBridgeError::InvalidPath(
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

/// Creates `dir` and any missing parents one level at a time, never through a symlink.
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
        if let Err(CrashRaceBridgeError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The files are committed. A warning must not prevent DB adoption,
            // even if the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "Crash race published, cleanup failed: {error}"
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
            if let CrashRaceBridgeError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// ------------------------------------------------------------------ entry point

/// Runs the race twice, verifies byte-exact replay, writes the race telemetry JSON, the
/// track / standings summary PNG and the SHA-256 delivery manifest to `out_dir/<name>/` and
/// publishes them into `db`.
///
/// Fails closed: the spec, the track and `out_dir` are validated first, the whole race and
/// every impact is computed and self-checked before anything is written, publishing is staged
/// on a copy of `db`, the files are written all-or-nothing without following symlinks, and
/// `db` is only replaced once every file is in place. On any error `db` and the job directory
/// are left as they were.
pub fn run_crash_race_bridge(
    spec: &CrashRaceBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<CrashRaceBridgeReport, CrashRaceBridgeError> {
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

    let track = Track::parse(&spec.track_text).map_err(|e| invalid(format!("track: {e}")))?;
    let course = Course::build(&track, spec)?;
    let track_summary = course.summary();

    // Two independent runs must agree byte for byte.
    let race_a = run_race(spec, &track, &course)?;
    let race_b = run_race(spec, &track, &course)?;
    let telemetry = telemetry_json(spec, &track_summary, &race_a);
    let telemetry_b = telemetry_json(spec, &track_summary, &race_b);
    let (sha_a, sha_b) = (
        sha256_hex(telemetry.as_bytes()),
        sha256_hex(telemetry_b.as_bytes()),
    );
    if telemetry != telemetry_b || race_a.runtime_checksum != race_b.runtime_checksum {
        return Err(CrashRaceBridgeError::ReplayMismatch {
            run_a: sha_a,
            run_b: sha_b,
        });
    }
    let replay = ReplayVerification {
        run_a_sha256: sha_a,
        run_b_sha256: sha_b,
        runtime_checksum: race_a.runtime_checksum,
        byte_exact: true,
    };

    let rgba = render_summary(spec, &course, &race_a);
    let png = mediaio::export_rgba_png_bytes(spec.plot_width, spec.plot_height, &rgba)
        .map_err(CrashRaceBridgeError::Render)?;
    let manifest = manifest_json(
        spec,
        &race_a,
        &[
            (
                "telemetry",
                TELEMETRY_FILE,
                AssetKind::Generic,
                telemetry.as_bytes(),
            ),
            ("summary", SUMMARY_FILE, AssetKind::Texture, &png),
        ],
    );
    let entries: [(&'static str, &'static str, AssetKind, &[u8]); 3] = [
        (
            "telemetry",
            TELEMETRY_FILE,
            AssetKind::Generic,
            telemetry.as_bytes(),
        ),
        ("summary", SUMMARY_FILE, AssetKind::Texture, &png),
        (
            "manifest",
            MANIFEST_FILE,
            AssetKind::Generic,
            manifest.as_bytes(),
        ),
    ];

    let job_dir = out_dir.join(&spec.name);
    let prefix = bridge_uri_prefix(&spec.name);
    let checksum_hex = format!("{:016x}", race_a.runtime_checksum);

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
            ("runtime_checksum".to_string(), checksum_hex.clone()),
            ("source".to_string(), "crash_race".to_string()),
            ("tool".to_string(), BRIDGE_TOOL_NAME.to_string()),
            ("tool_version".to_string(), BRIDGE_TOOL_VERSION.to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), kind, bytes.to_vec(), metadata);
        artifacts.push(CrashRaceArtifact {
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
            .ok_or_else(|| CrashRaceBridgeError::AssetDb(format!("{role} not published")))
    };
    let (telemetry_id, summary_id, manifest_id) =
        (id("telemetry")?, id("summary")?, id("manifest")?);
    for (dependent, depends_on) in [
        (summary_id, telemetry_id),
        (manifest_id, telemetry_id),
        (manifest_id, summary_id),
    ] {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| CrashRaceBridgeError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(CrashRaceBridgeError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    let files: Vec<(&str, &[u8])> = entries.iter().map(|&(_, f, _, b)| (f, b)).collect();
    write_artifacts_atomically(out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    let RaceOutcome {
        grid,
        ticks,
        frames,
        incidents,
        cars,
        standings,
        fastest_lap,
        championship,
        ratings,
        ..
    } = race_a;
    Ok(CrashRaceBridgeReport {
        name: spec.name.clone(),
        job_dir,
        track: track_summary,
        grid,
        ticks,
        frame_count: frames.len(),
        incidents,
        cars,
        standings,
        fastest_lap,
        championship,
        ratings,
        replay,
        artifacts,
        telemetry_json: telemetry,
        manifest_json: manifest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_validation_rejects_paths_and_reserved_names() {
        for bad in [
            "", "..", "a/b", "a\\b", "x.y", "-lead", "CON", "lpt9", "a b",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?} accepted");
        }
        for good in ["sprint_1", "Race-2", "a"] {
            assert!(validate_name(good).is_ok(), "{good:?} refused");
        }
    }

    #[test]
    fn stadium_track_parses_and_course_wraps() {
        let spec = CrashRaceBridgeSpec::sprint("unit");
        let track = Track::parse(&spec.track_text).expect("stadium parses");
        let course = Course::build(&track, &spec).expect("course");
        assert_eq!(course.pts.len(), 16);
        assert_eq!(course.cp_s.len(), 2);
        let (p0, _) = course.sample(0.0);
        let (pl, _) = course.sample(course.length);
        assert!((p0[0] - pl[0]).abs() < 1e-9 && (p0[1] - pl[1]).abs() < 1e-9);
        let (pm, _) = course.sample(-1.0);
        assert!(pm[0] < 0.0 || pm[1] > 0.0, "negative arc wraps backwards");
    }

    #[test]
    fn impact_lattice_is_braced_and_estimates_crush() {
        let body = impact_body(1000.0, 10.0);
        assert_eq!(body.nodes.len(), 12);
        assert_eq!(body.beams.len(), 3 * 6 + 2 * 12);
        let mass: f64 = body.nodes.iter().map(|n| n.mass).sum();
        assert!((mass - 1000.0).abs() < 1e-9);
        let est = crush_estimate(1000.0, 10.0);
        assert!(est > 0.0 && est < CRUSH_LEN_M);
    }

    #[test]
    fn fx_normalizes_negative_zero() {
        assert_eq!(fx(-0.0, 3), "0.000");
        assert_eq!(fx(-0.0001, 3), "0.000");
        assert_eq!(fx(1.5, 2), "1.50");
        assert_eq!(fx(f64::NAN, 2), "null");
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
            "crash-race",
        ));
        let mut spec = CrashRaceBridgeSpec::sprint("repeat");
        let mut db = AssetDb::new();
        let first = run_crash_race_bridge(&spec, &root.0, &mut db).unwrap();
        let old = db.clone();
        let job = &first.job_dir;
        fs::write(job.join("notes"), "keep").unwrap();
        #[cfg(unix)]
        let permissions = [&root.0, job].map(|p| (p, p.metadata().unwrap().permissions()));
        spec.incidents[0].glance_deg = 6.0;
        CHANGE.set(Some(change));
        let result = run_crash_race_bridge(&spec, &root.0, &mut db);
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
            assert_ne!(report.telemetry_json, first.telemetry_json);
            for art in &report.artifacts {
                assert!(
                    fs::read(&art.path).unwrap().as_slice()
                        == db.get_by_uri(&art.uri).unwrap().payload.as_slice()
                );
            }
        } else {
            let error = result.expect_err("overwrote a late occupant");
            assert!(matches!(error, CrashRaceBridgeError::Io { .. }));
            assert!(db.records().eq(old.records()));
            let message = error.to_string();
            if change == Change::StagedWrite {
                let last = first.artifact("manifest").unwrap();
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
                    Change::Directory | Change::File => art.role == "manifest",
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
        let retry = run_crash_race_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(retry.telemetry_json, first.telemetry_json);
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
        const CHILD: &str = "FORGE_TEST_CRASH_RACE_CLEANUP";
        if std::env::var_os(CHILD).is_some() {
            check(Change::DenyCleanup);
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash_race_bridge::rollback_tests::cleanup_denied_after_publication_adopts_assets_and_reports_stage", "--nocapture"])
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
