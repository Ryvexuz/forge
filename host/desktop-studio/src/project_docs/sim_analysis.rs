//! Fail-closed persistence for the Simulation Analysis workspace
//! (`StudioSessionData::studio_docs` key `"sim_analysis"`).
//!
//! Two-phase atomic restore contract:
//! - [`capture`] serializes all authored [`SimStudioState`] input parameters
//!   (`preset_idx`, `supported_strip`, `load_kn`, `stiffness_gpa`, `length_m`)
//!   into canonical JSON, returning `Ok(None)` when the studio is untouched at
//!   fresh default state.
//! - [`prepare`] parses and strictly validates the payload purely without
//!   mutating [`DesktopStudioApp`].
//! - [`install`] infallibly applies the validated parameters and recomputes the
//!   deterministic 1D analytic solver outputs so derived metrics are consistent.
//! - [`reset`] infallibly restores [`SimStudioState::default()`] when the key
//!   is absent from the loaded project.
//! - [`dirty_digest`] computes a deterministic SHA-256 digest of the authored
//!   fields (`Ok(None)` at default state).
//!
//! Transient and derived fields NOT serialized directly:
//! - `surface` (`Option<Arc<FemSurface>>`): transient 3D Tet10 display mesh.
//! - `relative_stress` (`Option<[f32; 16]>`): derived 3D stress ratio profile.
//! - `max_deflection_mm`, `max_stress_mpa`, `safety_factor`, `natural_freq_hz`,
//!   `solver_label`, `profile_y`: deterministically recomputed by `solve_fem()`.
//! - `solve_count`: transient session solve counter.

use std::collections::BTreeMap;

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::sha256::sha256;

use crate::DesktopStudioApp;
use crate::studio_shell::SimStudioState;

/// Canonical key for the Simulation Analysis document in `StudioSessionData::studio_docs`.
pub const DOC_KEY: &str = "sim_analysis";

/// Self-identifying format tag stored inside the canonical JSON envelope.
pub const FORMAT_TAG: &str = "broadsword.sim_analysis";

/// Supported schema version for `"sim_analysis"` project documents.
pub const FORMAT_VERSION: u64 = 1;

/// Maximum accepted payload size (64 KiB).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

const MAX_JSON_DEPTH: usize = 8;
const PRESET_COUNT: usize = 3; // BeamCase::{Cantilever, SimplySupported, CombinedCantilever}

// Bounds match `studio_shell::schema` (`sim.fem_elasticity_solve`) and `providers::studio_pipelines`.
const MIN_LOAD_KN: f32 = 0.1;
const MAX_LOAD_KN: f32 = 500.0;
const MIN_STIFFNESS_GPA: f32 = 1.0;
const MAX_STIFFNESS_GPA: f32 = 1000.0;
const MIN_LENGTH_M: f32 = 0.05;
const MAX_LENGTH_M: f32 = 20.0;

const ROOT_KEYS: &[&str] = &[
    "format",
    "length_m",
    "load_kn",
    "preset_idx",
    "stiffness_gpa",
    "supported_strip",
    "version",
];

/// Fully validated simulation analysis parameters ready for infallible install.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedSimAnalysis {
    preset_idx: usize,
    supported_strip: bool,
    load_kn: f32,
    stiffness_gpa: f32,
    length_m: f32,
}

impl PreparedSimAnalysis {
    #[must_use]
    pub fn preset_idx(&self) -> usize {
        self.preset_idx
    }

    #[must_use]
    pub fn supported_strip(&self) -> bool {
        self.supported_strip
    }

    #[must_use]
    pub fn load_kn(&self) -> f32 {
        self.load_kn
    }

    #[must_use]
    pub fn stiffness_gpa(&self) -> f32 {
        self.stiffness_gpa
    }

    #[must_use]
    pub fn length_m(&self) -> f32 {
        self.length_m
    }
}

/// Captures authored [`SimStudioState`] parameters as canonical JSON.
///
/// Returns `Ok(None)` when `app.workspace.interactive.sim` is at its untouched
/// default authored state, keeping fresh projects compact.
pub fn capture(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    let sim = &app.workspace.interactive.sim;
    validate_authored_state(sim)?;
    if is_default_state(sim) {
        return Ok(None);
    }

    let mut root = BTreeMap::new();
    root.insert("format".to_owned(), JsonValue::String(FORMAT_TAG.to_owned()));
    root.insert("version".to_owned(), JsonValue::Int(FORMAT_VERSION as i64));
    root.insert(
        "preset_idx".to_owned(),
        JsonValue::Int(sim.preset_idx as i64),
    );
    root.insert(
        "supported_strip".to_owned(),
        JsonValue::Bool(sim.supported_strip),
    );
    root.insert("load_kn".to_owned(), JsonValue::Float(f64::from(sim.load_kn)));
    root.insert(
        "stiffness_gpa".to_owned(),
        JsonValue::Float(f64::from(sim.stiffness_gpa)),
    );
    root.insert(
        "length_m".to_owned(),
        JsonValue::Float(f64::from(sim.length_m)),
    );

    let encoded = to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("failed to encode sim_analysis document: {e}"))?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "encoded sim_analysis document ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(Some(encoded))
}

/// Pure, fail-closed parse and validation of a `"sim_analysis"` payload.
///
/// Performs zero mutation of [`DesktopStudioApp`]. Rejects empty, oversized,
/// malformed, truncated, duplicate-key, unknown-field, missing-field,
/// wrong-format, wrong-version, non-finite, and out-of-bounds payloads.
pub fn prepare(payload: &str) -> Result<PreparedSimAnalysis, String> {
    if payload.is_empty() {
        return Err("sim_analysis payload is empty".into());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "sim_analysis payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            payload.len()
        ));
    }

    let opts = JsonOptions {
        max_bytes: MAX_PAYLOAD_BYTES,
        max_depth: MAX_JSON_DEPTH,
        reject_duplicate_keys: true,
        overflow_int_to_float: false,
    };
    let root = parse_json_with_options(payload, opts)
        .map_err(|e| format!("malformed sim_analysis JSON: {e}"))?;
    let map = require_exact_object(&root, ROOT_KEYS)?;

    let format = map
        .get("format")
        .and_then(JsonValue::as_str)
        .ok_or("sim_analysis missing string `format`")?;
    if format != FORMAT_TAG {
        return Err(format!(
            "unsupported sim_analysis format `{format}` (expected `{FORMAT_TAG}`)"
        ));
    }

    let version = map
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or("sim_analysis missing integer `version`")?;
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported sim_analysis version {version} (expected {FORMAT_VERSION})"
        ));
    }

    let preset_raw = map
        .get("preset_idx")
        .and_then(JsonValue::as_u64)
        .ok_or("sim_analysis `preset_idx` must be a non-negative integer")?;
    let preset_idx = usize::try_from(preset_raw)
        .map_err(|_| format!("sim_analysis `preset_idx` {preset_raw} overflows usize"))?;
    if preset_idx >= PRESET_COUNT {
        return Err(format!(
            "sim_analysis `preset_idx` {preset_idx} out of range (expected 0..{PRESET_COUNT})"
        ));
    }

    let supported_strip = map
        .get("supported_strip")
        .and_then(JsonValue::as_bool)
        .ok_or("sim_analysis `supported_strip` must be a boolean")?;

    let load_kn = require_f32_range(map, "load_kn", MIN_LOAD_KN, MAX_LOAD_KN)?;
    let stiffness_gpa =
        require_f32_range(map, "stiffness_gpa", MIN_STIFFNESS_GPA, MAX_STIFFNESS_GPA)?;
    let length_m = require_f32_range(map, "length_m", MIN_LENGTH_M, MAX_LENGTH_M)?;

    Ok(PreparedSimAnalysis {
        preset_idx,
        supported_strip,
        load_kn,
        stiffness_gpa,
        length_m,
    })
}

/// Infallibly installs validated simulation parameters and deterministically
/// recomputes the analytic solver outputs.
pub fn install(app: &mut DesktopStudioApp, prepared: PreparedSimAnalysis) {
    let mut sim = SimStudioState {
        surface: None,
        preset_idx: prepared.preset_idx,
        supported_strip: prepared.supported_strip,
        relative_stress: None,
        load_kn: prepared.load_kn,
        stiffness_gpa: prepared.stiffness_gpa,
        length_m: prepared.length_m,
        max_deflection_mm: 0.0,
        max_stress_mpa: 0.0,
        safety_factor: None,
        natural_freq_hz: None,
        solver_label: "1D BEAM ANALYTIC".to_owned(),
        profile_y: [0.0; 16],
        solve_count: 0,
    };
    sim.solve_fem();
    app.workspace.interactive.sim = sim;
}

/// Infallibly resets simulation state to clean defaults when `"sim_analysis"`
/// is absent from a loaded project.
pub fn reset(app: &mut DesktopStudioApp) {
    app.workspace.interactive.sim = SimStudioState::default();
}

/// Computes a deterministic SHA-256 digest of authored [`SimStudioState`]
/// fields, returning `Ok(None)` when untouched at default state.
///
/// Transient and derived fields (`surface`, `relative_stress`, solver outputs,
/// `solver_label`, `solve_count`) are excluded so recomputation does not alter
/// the digest.
pub fn dirty_digest(app: &DesktopStudioApp) -> Result<Option<[u8; 32]>, String> {
    let sim = &app.workspace.interactive.sim;
    validate_authored_state(sim)?;
    if is_default_state(sim) {
        return Ok(None);
    }

    let mut bytes = Vec::with_capacity(21);
    bytes.extend_from_slice(&(sim.preset_idx as u64).to_le_bytes());
    bytes.push(u8::from(sim.supported_strip));
    bytes.extend_from_slice(&sim.load_kn.to_bits().to_le_bytes());
    bytes.extend_from_slice(&sim.stiffness_gpa.to_bits().to_le_bytes());
    bytes.extend_from_slice(&sim.length_m.to_bits().to_le_bytes());
    Ok(Some(sha256(&bytes)))
}

fn is_default_state(sim: &SimStudioState) -> bool {
    let defaults = SimStudioState::default();
    sim.preset_idx == defaults.preset_idx
        && sim.supported_strip == defaults.supported_strip
        && sim.load_kn.to_bits() == defaults.load_kn.to_bits()
        && sim.stiffness_gpa.to_bits() == defaults.stiffness_gpa.to_bits()
        && sim.length_m.to_bits() == defaults.length_m.to_bits()
}

fn validate_authored_state(sim: &SimStudioState) -> Result<(), String> {
    if sim.preset_idx >= PRESET_COUNT {
        return Err(format!(
            "sim_analysis `preset_idx` {} out of range (expected 0..{PRESET_COUNT})",
            sim.preset_idx
        ));
    }
    validate_f32_bounds("load_kn", sim.load_kn, MIN_LOAD_KN, MAX_LOAD_KN)?;
    validate_f32_bounds(
        "stiffness_gpa",
        sim.stiffness_gpa,
        MIN_STIFFNESS_GPA,
        MAX_STIFFNESS_GPA,
    )?;
    validate_f32_bounds("length_m", sim.length_m, MIN_LENGTH_M, MAX_LENGTH_M)?;
    Ok(())
}

fn validate_f32_bounds(name: &str, value: f32, min: f32, max: f32) -> Result<(), String> {
    if !value.is_finite() || !(min..=max).contains(&value) {
        return Err(format!(
            "sim_analysis `{name}` ({value}) out of bounds (expected finite {min}..={max})"
        ));
    }
    Ok(())
}

fn require_exact_object<'a>(
    val: &'a JsonValue,
    expected_keys: &[&str],
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let map = val
        .as_object()
        .ok_or("sim_analysis payload must be a JSON object")?;
    for &key in expected_keys {
        if !map.contains_key(key) {
            return Err(format!("sim_analysis missing required field `{key}`"));
        }
    }
    for key in map.keys() {
        if !expected_keys.contains(&key.as_str()) {
            return Err(format!("sim_analysis contains unknown field `{key}`"));
        }
    }
    Ok(map)
}

fn require_f32_range(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    min: f32,
    max: f32,
) -> Result<f32, String> {
    let raw = map
        .get(key)
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| format!("sim_analysis `{key}` must be a finite number"))?;
    if !raw.is_finite() || !(f64::from(min)..=f64::from(max)).contains(&raw) {
        return Err(format!(
            "sim_analysis `{key}` ({raw}) out of bounds (expected finite {min}..={max})"
        ));
    }
    let out = raw as f32;
    validate_f32_bounds(key, out, min, max)?;
    Ok(out)
}
