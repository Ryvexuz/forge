//! Fail-closed persistence for the CAD Studio workspace and OCCT parametric CAD part
//! (`StudioSessionData::studio_docs` key `"cad"`).
//!
//! Two-phase atomic restore contract:
//! - [`capture`] serializes the CAD workspace state (`CadStudioState`) and any active parametric
//!   OCCT part (`ActiveCadPart`, serialized via `OcctPartSession::save_to_string`) into canonical
//!   JSON, returning `Ok(None)` when CAD is completely untouched at default state.
//! - [`prepare`] parses and validates the payload purely without mutating `DesktopStudioApp`.
//!   When the native OCCT library is available, embedded `PCAD_V1` parts are rebuilt via
//!   `OcctPartSession::load_from_str`; when OCCT is absent, `PCAD_V1` syntax, bounds, DAG
//!   acyclicity, and command history are still strictly validated in pure Rust and preserved in a
//!   [`crate::cad_workspace::DeferredCadPart`] so valid projects round-trip without panicking while
//!   corrupt payloads always fail closed.
//! - [`install`] applies a validated [`PreparedCadPart`] infallibly to `DesktopStudioApp`.

use std::collections::BTreeMap;

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::sha256::sha256;

use crate::cad_workspace::{
    ActiveCadPart, CadPreset, OcctBrepPreset, is_occt_available, validate_cad_part_id,
    validate_cad_tessellation_deflection,
};
use crate::studio_shell::CadStudioState;

/// Canonical `StudioSessionData::studio_docs` key (matches `StudioDoc::Cad.doc_name()`).
pub const DOC_KEY: &str = "cad";

/// Self-identifying format tag stored inside the JSON envelope.
pub const FORMAT_TAG: &str = "broadsword.cad_part";

/// Supported schema version for `"cad"` project documents.
pub const FORMAT_VERSION: u64 = 1;

/// Maximum accepted payload size (2 MiB, bounded comfortably below `session::MAX_DOCS_BYTES`).
pub const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

const MAX_JSON_DEPTH: usize = 16;
const MAX_PCAD_BYTES: usize = 2 * 1024 * 1024;
const MIN_DIM_M: f32 = 1e-4;
const MAX_DIM_M: f32 = 10.0;
const MAX_FILLET_M: f32 = 5.0;
const MAX_FILLET_TO_MIN_DIM_RATIO: f32 = 0.49;
const MAX_METRIC_BYTES: usize = 256 << 20;
const MAX_METRIC_COUNT: usize = 100_000_000;

const ROOT_KEYS: &[&str] = &["cad_state", "format", "occt_part", "version"];
const CAD_STATE_KEYS: &[&str] = &[
    "dims_m",
    "fillet_r_m",
    "last_gcode_bytes",
    "last_step_bytes",
    "last_step_face_count",
    "last_stl_bytes",
    "last_tri_count",
    "last_vert_count",
    "solid_kind_idx",
];
const OCCT_PART_KEYS: &[&str] = &[
    "part_id",
    "pcad_v1",
    "preset",
    "tess_ang_deflection_rad",
    "tess_lin_deflection_mm",
];

/// Fully validated CAD workspace and optional OCCT parametric part ready for infallible install.
pub struct PreparedCadPart {
    cad_state: CadStudioState,
    active_part: Option<ActiveCadPart>,
}

impl PreparedCadPart {
    pub fn cad_state(&self) -> &CadStudioState {
        &self.cad_state
    }

    pub fn active_part(&self) -> Option<&ActiveCadPart> {
        self.active_part.as_ref()
    }

    pub fn has_live_occt(&self) -> bool {
        self.active_part
            .as_ref()
            .is_some_and(ActiveCadPart::is_live)
    }
}

/// Captures the CAD Studio workspace and optional OCCT parametric part into canonical JSON.
///
/// Returns `Ok(None)` when `app.workspace.interactive.cad` is at fresh default state and no
/// OCCT parametric part is active, keeping untouched projects compact.
pub fn capture(app: &crate::DesktopStudioApp) -> Result<Option<String>, String> {
    let cad = &app.workspace.interactive.cad;
    let active = app.cad_part.as_ref();
    if active.is_none() && cad_state_is_default(cad) {
        return Ok(None);
    }
    let encoded = encode_cad_part(cad, active)?;
    Ok(Some(encoded))
}

/// Parses and validates a persisted `"cad"` document payload without mutating `DesktopStudioApp`.
pub fn prepare(payload: &str) -> Result<PreparedCadPart, String> {
    prepare_with_occt(payload, is_occt_available())
}

/// Infallibly installs a validated [`PreparedCadPart`] into `DesktopStudioApp`.
pub fn install(app: &mut crate::DesktopStudioApp, prepared: PreparedCadPart) {
    app.workspace.interactive.cad = prepared.cad_state;
    app.cad_part = prepared.active_part;
    app.cached_occt_cad_vis_mesh = None;
}

/// Resets CAD studio document fields that are not carried by legacy `BSSESSION 1` settings when
/// opening a project with no `"cad"` document entry.
pub fn reset(app: &mut crate::DesktopStudioApp) {
    let defaults = CadStudioState::default();
    let cad = &mut app.workspace.interactive.cad;
    cad.dims_m = defaults.dims_m;
    cad.last_step_bytes = 0;
    cad.last_stl_bytes = 0;
    cad.last_gcode_bytes = 0;
    cad.last_tri_count = 0;
    cad.last_vert_count = 0;
    cad.last_step_face_count = 0;
    app.cad_part = None;
    app.cached_occt_cad_vis_mesh = None;
}

/// Computes a deterministic SHA-256 digest of all persisted CAD workspace and OCCT part state.
pub fn state_digest(app: &crate::DesktopStudioApp) -> Result<[u8; 32], String> {
    let cad = &app.workspace.interactive.cad;
    let mut bytes = Vec::with_capacity(128);
    bytes.extend_from_slice(&(cad.solid_kind_idx as u64).to_le_bytes());
    for d in cad.dims_m {
        bytes.extend_from_slice(&d.to_bits().to_le_bytes());
    }
    bytes.extend_from_slice(&cad.fillet_r_m.to_bits().to_le_bytes());
    bytes.extend_from_slice(&(cad.last_step_bytes as u64).to_le_bytes());
    bytes.extend_from_slice(&(cad.last_stl_bytes as u64).to_le_bytes());
    bytes.extend_from_slice(&(cad.last_gcode_bytes as u64).to_le_bytes());
    bytes.extend_from_slice(&(cad.last_tri_count as u64).to_le_bytes());
    bytes.extend_from_slice(&(cad.last_vert_count as u64).to_le_bytes());
    bytes.extend_from_slice(&(cad.last_step_face_count as u64).to_le_bytes());
    match app.cad_part.as_ref() {
        Some(part) => {
            bytes.push(1);
            bytes.extend_from_slice(&part.state_digest()?);
        }
        None => bytes.push(0),
    }
    Ok(sha256(&bytes))
}

fn cad_state_is_default(cad: &CadStudioState) -> bool {
    cad_state_eq(cad, &CadStudioState::default())
}

fn cad_state_eq(a: &CadStudioState, b: &CadStudioState) -> bool {
    a.solid_kind_idx == b.solid_kind_idx
        && a.dims_m[0].to_bits() == b.dims_m[0].to_bits()
        && a.dims_m[1].to_bits() == b.dims_m[1].to_bits()
        && a.dims_m[2].to_bits() == b.dims_m[2].to_bits()
        && a.fillet_r_m.to_bits() == b.fillet_r_m.to_bits()
        && a.last_step_bytes == b.last_step_bytes
        && a.last_stl_bytes == b.last_stl_bytes
        && a.last_gcode_bytes == b.last_gcode_bytes
        && a.last_tri_count == b.last_tri_count
        && a.last_vert_count == b.last_vert_count
        && a.last_step_face_count == b.last_step_face_count
}

fn validate_cad_studio_state(cad: &CadStudioState) -> Result<(), String> {
    if cad.solid_kind_idx >= CadPreset::ALL.len() {
        return Err(format!(
            "CAD solid_kind_idx {} out of range (expected 0..{})",
            cad.solid_kind_idx,
            CadPreset::ALL.len()
        ));
    }
    let mut min_dim = f32::INFINITY;
    for (axis, &d) in cad.dims_m.iter().enumerate() {
        if !d.is_finite() || !(MIN_DIM_M..=MAX_DIM_M).contains(&d) {
            return Err(format!(
                "CAD dims_m[{axis}]={d} is invalid (expected finite {MIN_DIM_M}..={MAX_DIM_M} m)"
            ));
        }
        min_dim = min_dim.min(d);
    }
    let max_fillet = (min_dim * MAX_FILLET_TO_MIN_DIM_RATIO).min(MAX_FILLET_M);
    if !cad.fillet_r_m.is_finite() || cad.fillet_r_m < 0.0 || cad.fillet_r_m > max_fillet {
        return Err(format!(
            "CAD fillet_r_m={} is invalid (expected finite 0.0..={max_fillet:.6} m)",
            cad.fillet_r_m
        ));
    }
    for (name, val, limit) in [
        ("last_step_bytes", cad.last_step_bytes, MAX_METRIC_BYTES),
        ("last_stl_bytes", cad.last_stl_bytes, MAX_METRIC_BYTES),
        ("last_gcode_bytes", cad.last_gcode_bytes, MAX_METRIC_BYTES),
        ("last_tri_count", cad.last_tri_count, MAX_METRIC_COUNT),
        ("last_vert_count", cad.last_vert_count, MAX_METRIC_COUNT),
        (
            "last_step_face_count",
            cad.last_step_face_count,
            MAX_METRIC_COUNT,
        ),
    ] {
        if val > limit {
            return Err(format!("CAD {name}={val} exceeds limit {limit}"));
        }
    }
    Ok(())
}

fn encode_cad_part(
    cad: &CadStudioState,
    active_part: Option<&ActiveCadPart>,
) -> Result<String, String> {
    validate_cad_studio_state(cad)?;

    let mut cad_obj = BTreeMap::new();
    cad_obj.insert(
        "solid_kind_idx".into(),
        JsonValue::Int(cad.solid_kind_idx as i64),
    );
    cad_obj.insert(
        "dims_m".into(),
        JsonValue::Array(
            cad.dims_m
                .into_iter()
                .map(|v| JsonValue::Float(f64::from(v)))
                .collect(),
        ),
    );
    cad_obj.insert(
        "fillet_r_m".into(),
        JsonValue::Float(f64::from(if cad.fillet_r_m == 0.0 {
            0.0
        } else {
            cad.fillet_r_m
        })),
    );
    cad_obj.insert(
        "last_step_bytes".into(),
        JsonValue::Int(cad.last_step_bytes as i64),
    );
    cad_obj.insert(
        "last_stl_bytes".into(),
        JsonValue::Int(cad.last_stl_bytes as i64),
    );
    cad_obj.insert(
        "last_gcode_bytes".into(),
        JsonValue::Int(cad.last_gcode_bytes as i64),
    );
    cad_obj.insert(
        "last_tri_count".into(),
        JsonValue::Int(cad.last_tri_count as i64),
    );
    cad_obj.insert(
        "last_vert_count".into(),
        JsonValue::Int(cad.last_vert_count as i64),
    );
    cad_obj.insert(
        "last_step_face_count".into(),
        JsonValue::Int(cad.last_step_face_count as i64),
    );

    let occt_val = match active_part {
        Some(part) => {
            validate_cad_part_id(part.part_id())?;
            validate_cad_tessellation_deflection(
                part.tess_lin_deflection_mm(),
                part.tess_ang_deflection_rad(),
            )?;
            let pcad_v1 = part.save_pcad_string()?;
            if pcad_v1.is_empty() || pcad_v1.len() > MAX_PCAD_BYTES {
                return Err(format!(
                    "CAD PCAD_V1 payload length {} out of bounds (1..={MAX_PCAD_BYTES})",
                    pcad_v1.len()
                ));
            }
            let mut occt_obj = BTreeMap::new();
            occt_obj.insert("part_id".into(), JsonValue::String(part.part_id().into()));
            occt_obj.insert(
                "preset".into(),
                match part.preset() {
                    Some(preset) => JsonValue::String(preset.name().into()),
                    None => JsonValue::Null,
                },
            );
            occt_obj.insert(
                "tess_lin_deflection_mm".into(),
                JsonValue::Float(part.tess_lin_deflection_mm()),
            );
            occt_obj.insert(
                "tess_ang_deflection_rad".into(),
                JsonValue::Float(part.tess_ang_deflection_rad()),
            );
            occt_obj.insert("pcad_v1".into(), JsonValue::String(pcad_v1));
            JsonValue::Object(occt_obj)
        }
        None => JsonValue::Null,
    };

    let mut root = BTreeMap::new();
    root.insert("format".into(), JsonValue::String(FORMAT_TAG.into()));
    root.insert("version".into(), JsonValue::Int(FORMAT_VERSION as i64));
    root.insert("cad_state".into(), JsonValue::Object(cad_obj));
    root.insert("occt_part".into(), occt_val);

    let encoded = to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("failed to encode CAD project document: {e}"))?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "encoded CAD project document ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(encoded)
}

fn prepare_with_occt(payload: &str, allow_live_occt: bool) -> Result<PreparedCadPart, String> {
    if payload.is_empty() {
        return Err("CAD project document payload is empty".into());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "CAD project document payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            payload.len()
        ));
    }
    let root = parse_json_with_options(
        payload,
        JsonOptions::strict(MAX_PAYLOAD_BYTES, MAX_JSON_DEPTH),
    )
    .map_err(|e| format!("malformed CAD project document JSON: {e}"))?;

    let root_obj = require_exact_object(&root, ROOT_KEYS, "root")?;

    let format = root_obj
        .get("format")
        .and_then(JsonValue::as_str)
        .ok_or("CAD project document missing string `format`")?;
    if format != FORMAT_TAG {
        return Err(format!(
            "unsupported CAD project document format `{format}` (expected `{FORMAT_TAG}`)"
        ));
    }

    let version = root_obj
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or("CAD project document missing integer `version`")?;
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported CAD project document version {version} (expected {FORMAT_VERSION})"
        ));
    }

    let cad_state = parse_cad_state(
        root_obj
            .get("cad_state")
            .ok_or("CAD project document missing `cad_state`")?,
    )?;

    let occt_val = root_obj
        .get("occt_part")
        .ok_or("CAD project document missing `occt_part`")?;
    let active_part = match occt_val {
        JsonValue::Null => None,
        JsonValue::Object(_) => Some(parse_occt_part(occt_val, allow_live_occt)?),
        _ => return Err("CAD project document `occt_part` must be an object or null".into()),
    };

    Ok(PreparedCadPart {
        cad_state,
        active_part,
    })
}

fn require_exact_object<'a>(
    val: &'a JsonValue,
    expected_keys: &[&str],
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let map = val
        .as_object()
        .ok_or_else(|| format!("CAD project document `{context}` must be a JSON object"))?;
    for &key in expected_keys {
        if !map.contains_key(key) {
            return Err(format!(
                "CAD project document `{context}` missing required field `{key}`"
            ));
        }
    }
    for key in map.keys() {
        if !expected_keys.contains(&key.as_str()) {
            return Err(format!(
                "CAD project document `{context}` contains unknown field `{key}`"
            ));
        }
    }
    Ok(map)
}

fn require_strict_usize(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    max: usize,
) -> Result<usize, String> {
    let raw = map
        .get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("CAD field `{key}` must be a non-negative integer"))?;
    let val = usize::try_from(raw)
        .map_err(|_| format!("CAD field `{key}` value {raw} overflows usize"))?;
    if val > max {
        return Err(format!("CAD field `{key}` value {val} exceeds limit {max}"));
    }
    Ok(val)
}

fn require_finite_f32(val: &JsonValue, name: &str) -> Result<f32, String> {
    let raw = val
        .as_f64()
        .ok_or_else(|| format!("CAD field `{name}` must be a finite number"))?;
    let out = raw as f32;
    if !out.is_finite() {
        return Err(format!("CAD field `{name}` is not finite"));
    }
    Ok(out)
}

fn parse_cad_state(val: &JsonValue) -> Result<CadStudioState, String> {
    let map = require_exact_object(val, CAD_STATE_KEYS, "cad_state")?;

    let solid_kind_idx = require_strict_usize(map, "solid_kind_idx", CadPreset::ALL.len() - 1)?;

    let dims_arr = map
        .get("dims_m")
        .and_then(JsonValue::as_array)
        .ok_or("CAD `dims_m` must be an array of 3 numbers")?;
    if dims_arr.len() != 3 {
        return Err(format!(
            "CAD `dims_m` must have length 3, got {}",
            dims_arr.len()
        ));
    }
    let dims_m = [
        require_finite_f32(&dims_arr[0], "dims_m[0]")?,
        require_finite_f32(&dims_arr[1], "dims_m[1]")?,
        require_finite_f32(&dims_arr[2], "dims_m[2]")?,
    ];

    let mut fillet_r_m = require_finite_f32(
        map.get("fillet_r_m").ok_or("CAD missing `fillet_r_m`")?,
        "fillet_r_m",
    )?;
    if fillet_r_m == 0.0 {
        fillet_r_m = 0.0;
    }

    let cad = CadStudioState {
        solid_kind_idx,
        dims_m,
        fillet_r_m,
        last_step_bytes: require_strict_usize(map, "last_step_bytes", MAX_METRIC_BYTES)?,
        last_stl_bytes: require_strict_usize(map, "last_stl_bytes", MAX_METRIC_BYTES)?,
        last_gcode_bytes: require_strict_usize(map, "last_gcode_bytes", MAX_METRIC_BYTES)?,
        last_tri_count: require_strict_usize(map, "last_tri_count", MAX_METRIC_COUNT)?,
        last_vert_count: require_strict_usize(map, "last_vert_count", MAX_METRIC_COUNT)?,
        last_step_face_count: require_strict_usize(map, "last_step_face_count", MAX_METRIC_COUNT)?,
    };
    validate_cad_studio_state(&cad)?;
    Ok(cad)
}

fn parse_occt_part(val: &JsonValue, allow_live_occt: bool) -> Result<ActiveCadPart, String> {
    let map = require_exact_object(val, OCCT_PART_KEYS, "occt_part")?;

    let part_id = map
        .get("part_id")
        .and_then(JsonValue::as_str)
        .ok_or("CAD `occt_part.part_id` must be a string")?;
    validate_cad_part_id(part_id)?;

    let preset = match map
        .get("preset")
        .ok_or("CAD `occt_part` missing `preset`")?
    {
        JsonValue::Null => None,
        JsonValue::String(name) => Some(OcctBrepPreset::from_name(name)?),
        _ => return Err("CAD `occt_part.preset` must be a string or null".into()),
    };

    let tess_lin_deflection_mm = map
        .get("tess_lin_deflection_mm")
        .and_then(JsonValue::as_f64)
        .ok_or("CAD `occt_part.tess_lin_deflection_mm` must be a finite number")?;
    let tess_ang_deflection_rad = map
        .get("tess_ang_deflection_rad")
        .and_then(JsonValue::as_f64)
        .ok_or("CAD `occt_part.tess_ang_deflection_rad` must be a finite number")?;
    validate_cad_tessellation_deflection(tess_lin_deflection_mm, tess_ang_deflection_rad)?;

    let pcad_v1 = map
        .get("pcad_v1")
        .and_then(JsonValue::as_str)
        .ok_or("CAD `occt_part.pcad_v1` must be a string")?;
    if pcad_v1.is_empty() || pcad_v1.len() > MAX_PCAD_BYTES {
        return Err(format!(
            "CAD `occt_part.pcad_v1` length {} out of bounds (1..={MAX_PCAD_BYTES})",
            pcad_v1.len()
        ));
    }

    ActiveCadPart::restore_from_pcad_str_with_occt(
        part_id,
        preset,
        pcad_v1,
        tess_lin_deflection_mm,
        tess_ang_deflection_rad,
        allow_live_occt,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DesktopStudioApp;
    use crate::cad_workspace::{
        CadWorkspace, DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD, DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
        DeferredCadPart,
    };
    use parametric_cad::codec::encode_document;
    use parametric_cad::history::CommandHistory;
    use parametric_cad::occt::{
        FLANGE_SKETCH_ID, FlangedBracketParams, build_flanged_bracket_document,
    };
    use parametric_cad::settings::ParametricConfig;

    fn sample_pcad_v1() -> String {
        let cfg = ParametricConfig::default_config().expect("default parametric config");
        let params = FlangedBracketParams {
            flange_width_mm: 120.0,
            flange_depth_mm: 90.0,
            flange_thickness_mm: 14.0,
            ..FlangedBracketParams::default()
        };
        let doc = build_flanged_bracket_document(params).expect("flanged bracket doc");
        let hist = CommandHistory::new();
        encode_document(&doc, &hist, &cfg).expect("encode PCAD_V1")
    }

    #[test]
    fn default_cad_state_captures_none() {
        let app = DesktopStudioApp::new_cpu_preview();
        assert_eq!(capture(&app).expect("capture default"), None);
    }

    #[test]
    fn workspace_state_roundtrips_without_occt_part() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.cad.solid_kind_idx = 2;
        app.workspace.interactive.cad.dims_m = [0.32, 0.18, 0.12];
        app.workspace.interactive.cad.fillet_r_m = 0.015;
        app.workspace.interactive.cad.last_step_bytes = 4096;
        app.workspace.interactive.cad.last_tri_count = 320;
        app.workspace.interactive.cad.last_vert_count = 162;
        app.workspace.interactive.cad.last_step_face_count = 10;

        let encoded = capture(&app)
            .expect("capture")
            .expect("edited CAD must capture Some");
        let prepared = prepare(&encoded).expect("prepare");
        assert!(prepared.active_part().is_none());

        let mut reopened = DesktopStudioApp::new_cpu_preview();
        install(&mut reopened, prepared);
        assert!(cad_state_eq(
            &reopened.workspace.interactive.cad,
            &app.workspace.interactive.cad
        ));
        assert!(reopened.cad_part.is_none());
        assert_eq!(
            state_digest(&reopened).expect("reopened digest"),
            state_digest(&app).expect("orig digest")
        );
        assert_eq!(
            capture(&reopened).expect("re-capture").as_deref(),
            Some(encoded.as_str())
        );

        reset(&mut reopened);
        assert_eq!(
            reopened.workspace.interactive.cad.dims_m,
            CadStudioState::default().dims_m
        );
        assert_eq!(reopened.workspace.interactive.cad.last_step_bytes, 0);
        assert!(reopened.cad_part.is_none());
    }

    #[test]
    fn deferred_pcad_part_roundtrips_when_occt_is_absent() {
        let pcad = sample_pcad_v1();
        let deferred = DeferredCadPart::from_pcad_str(
            "custom_bracket",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &pcad,
            0.03,
            0.12,
        )
        .expect("deferred part");
        let feature_count = deferred.document().features.len();
        assert_eq!(feature_count, 8);

        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.cad.dims_m = [0.12, 0.032, 0.09];
        app.workspace.interactive.cad.fillet_r_m = 0.0025;
        app.cad_part = Some(ActiveCadPart::deferred(deferred));

        let encoded = capture(&app)
            .expect("capture")
            .expect("deferred part must capture Some");

        // Force OCCT-absent restore path to verify graceful degradation on every host.
        let prepared = prepare_with_occt(&encoded, false).expect("prepare without OCCT");
        assert!(!prepared.has_live_occt());
        let restored = prepared
            .active_part()
            .expect("restored deferred part")
            .as_deferred()
            .expect("must stay deferred when OCCT disabled");
        assert_eq!(restored.part_id(), "custom_bracket");
        assert_eq!(restored.preset(), Some(OcctBrepPreset::FlangedBracketBrep));
        assert_eq!(restored.document().features.len(), feature_count);
        assert_eq!(restored.pcad_v1(), pcad);
        assert_eq!(restored.tess_lin_deflection_mm(), 0.03);
        assert_eq!(restored.tess_ang_deflection_rad(), 0.12);

        let mut reopened = DesktopStudioApp::new_cpu_preview();
        install(&mut reopened, prepared);
        assert_eq!(
            capture(&reopened).expect("re-capture").as_deref(),
            Some(encoded.as_str())
        );
    }

    #[test]
    fn live_occt_session_roundtrips_with_edited_dimensions_when_available() {
        if !is_occt_available() {
            // Still verify `prepare` accepts a valid PCAD_V1 payload gracefully without OCCT.
            let pcad = sample_pcad_v1();
            let deferred = DeferredCadPart::from_pcad_str(
                "flanged_bracket_brep",
                Some(OcctBrepPreset::FlangedBracketBrep),
                &pcad,
                DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
                DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
            )
            .expect("deferred part");
            let encoded = encode_cad_part(
                &CadStudioState::default(),
                Some(&ActiveCadPart::deferred(deferred)),
            )
            .expect("encode");
            let prepared = prepare(&encoded).expect("prepare without OCCT");
            assert!(!prepared.has_live_occt());
            assert_eq!(prepared.active_part().unwrap().document().features.len(), 8);
            return;
        }

        let mut ws =
            CadWorkspace::flanged_bracket("flanged_bracket_brep", FlangedBracketParams::default())
                .expect("live OCCT flanged bracket");
        ws.edit_dimension(FLANGE_SKETCH_ID, "flange_w", 135.0)
            .expect("edit flange_w");
        ws.set_tessellation_deflection(0.025, 0.12)
            .expect("set tessellation deflection");

        let orig_mass = ws.mass_properties().expect("orig mass_properties");
        let orig_counts = ws.counts().expect("orig counts");
        let orig_pcad = ws.save_pcad_string().expect("orig PCAD_V1");

        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.cad.solid_kind_idx = 1;
        app.workspace.interactive.cad.dims_m = [0.135, 0.030, 0.080];
        app.workspace.interactive.cad.fillet_r_m = 0.0025;
        app.cad_part = Some(ActiveCadPart::live(ws));

        let encoded = capture(&app)
            .expect("capture")
            .expect("live OCCT part must capture Some");
        let prepared = prepare(&encoded).expect("prepare live OCCT");
        assert!(prepared.has_live_occt());

        let mut reopened = DesktopStudioApp::new_cpu_preview();
        install(&mut reopened, prepared);

        let restored_ws = reopened
            .cad_part
            .as_ref()
            .and_then(ActiveCadPart::as_live)
            .expect("live CadWorkspace restored");
        assert_eq!(restored_ws.part_id(), "flanged_bracket_brep");
        assert_eq!(
            restored_ws.preset(),
            Some(OcctBrepPreset::FlangedBracketBrep)
        );
        assert_eq!(restored_ws.tess_lin_deflection_mm(), 0.025);
        assert_eq!(restored_ws.tess_ang_deflection_rad(), 0.12);
        assert_eq!(
            restored_ws.save_pcad_string().expect("reopened PCAD_V1"),
            orig_pcad
        );

        let restored_mass = restored_ws.mass_properties().expect("restored mass");
        let restored_counts = restored_ws.counts().expect("restored counts");
        assert!((restored_mass.volume_mm3 - orig_mass.volume_mm3).abs() < 1e-4);
        assert_eq!(restored_counts, orig_counts);

        let step = restored_ws.export_step_ap214().expect("STEP AP214 export");
        assert!(
            step.step_text
                .contains("MANIFOLD_SOLID_BREP('flanged_bracket_brep'")
        );
    }

    #[test]
    fn rejects_corrupt_truncated_nan_invalid_index_and_oversized_payloads() {
        let base_cad = CadStudioState {
            solid_kind_idx: 1,
            dims_m: [0.25, 0.125, 0.0625],
            fillet_r_m: 0.015625,
            ..CadStudioState::default()
        };
        let valid = encode_cad_part(&base_cad, None).expect("encode valid");
        assert!(prepare(&valid).is_ok());

        // Empty, malformed, truncated, trailing junk, duplicate keys.
        assert!(prepare("").is_err());
        assert!(prepare("not json at all").is_err());
        assert!(prepare(&valid[..valid.len() / 2]).is_err());
        assert!(prepare(&format!("{valid} trailing")).is_err());
        assert!(
            prepare(r#"{"format":"broadsword.cad_part","format":"broadsword.cad_part"}"#).is_err()
        );

        let must_reject = |label: &str, mutated: String| {
            assert_ne!(
                mutated, valid,
                "test mutation `{label}` must change payload"
            );
            assert!(
                prepare(&mutated).is_err(),
                "test case `{label}` must fail closed"
            );
        };

        // Unknown format or version, extra/missing fields.
        must_reject(
            "unknown_format",
            valid.replace(FORMAT_TAG, "broadsword.other"),
        );
        must_reject("version_2", valid.replace("\"version\":1", "\"version\":2"));
        must_reject("version_0", valid.replace("\"version\":1", "\"version\":0"));
        must_reject(
            "extra_root_field",
            valid.replace("\"version\":1", "\"version\":1,\"extra\":true"),
        );

        // Invalid solid_kind_idx (out of bounds, negative, float).
        must_reject(
            "solid_kind_oob",
            valid.replace("\"solid_kind_idx\":1", "\"solid_kind_idx\":3"),
        );
        must_reject(
            "solid_kind_neg",
            valid.replace("\"solid_kind_idx\":1", "\"solid_kind_idx\":-1"),
        );
        must_reject(
            "solid_kind_float",
            valid.replace("\"solid_kind_idx\":1", "\"solid_kind_idx\":1.5"),
        );

        // NaN/Inf/zero/negative/out-of-range dimensions and wrong array length.
        must_reject("dim_nan", valid.replace("0.25", "NaN"));
        must_reject("dim_inf", valid.replace("0.25", "Infinity"));
        must_reject("dim_zero", valid.replace("0.25", "0.0"));
        must_reject("dim_neg", valid.replace("0.25", "-0.25"));
        must_reject("dim_too_large", valid.replace("0.25", "100.0"));
        must_reject("dim_too_small", valid.replace("0.25", "0.00001"));
        must_reject(
            "dim_wrong_len",
            valid.replace("[0.25,0.125,0.0625]", "[0.25,0.125]"),
        );

        // Invalid fillet radius (negative or larger than min_dim * 0.49).
        must_reject("fillet_neg", valid.replace("0.015625", "-0.001"));
        must_reject("fillet_too_large", valid.replace("0.015625", "0.05"));

        // Invalid metric counters.
        must_reject(
            "metric_neg",
            valid.replace("\"last_step_bytes\":0", "\"last_step_bytes\":-1"),
        );
        must_reject(
            "metric_huge",
            valid.replace("\"last_tri_count\":0", "\"last_tri_count\":999999999999"),
        );

        // Oversized payload.
        let oversized = " ".repeat(MAX_PAYLOAD_BYTES + 1);
        assert!(prepare(&oversized).is_err());
    }

    #[test]
    fn rejects_corrupt_pcad_v1_even_when_occt_is_absent() {
        let pcad = sample_pcad_v1();
        let deferred = DeferredCadPart::from_pcad_str(
            "custom_part_name",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &pcad,
            DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        )
        .expect("deferred part");
        let valid = encode_cad_part(
            &CadStudioState::default(),
            Some(&ActiveCadPart::deferred(deferred)),
        )
        .expect("encode with occt_part");

        // Corrupt PCAD magic, truncated PCAD, NaN dimension in PCAD, unknown preset, bad deflection.
        let cases: [(&str, String); 8] = [
            ("bad_pcad_magic", valid.replace("PCAD_V1", "PCAD_V99")),
            ("truncated_pcad", valid.replace("END_PCAD_V1\\n", "")),
            ("nan_in_pcad", valid.replace("value_mm=120", "value_mm=NaN")),
            (
                "unknown_preset",
                valid.replace(
                    "\"preset\":\"flanged_bracket_brep\"",
                    "\"preset\":\"no_such_preset\"",
                ),
            ),
            (
                "zero_lin_deflection",
                valid.replace(
                    "\"tess_lin_deflection_mm\":0.02",
                    "\"tess_lin_deflection_mm\":0.0",
                ),
            ),
            (
                "neg_ang_deflection",
                valid.replace(
                    "\"tess_ang_deflection_rad\":0.1",
                    "\"tess_ang_deflection_rad\":-0.1",
                ),
            ),
            (
                "empty_part_id",
                valid.replace("\"part_id\":\"custom_part_name\"", "\"part_id\":\"\""),
            ),
            (
                "extra_occt_field",
                valid.replace(
                    "\"part_id\":\"custom_part_name\"",
                    "\"part_id\":\"custom_part_name\",\"bogus\":1",
                ),
            ),
        ];

        for (label, bad) in &cases {
            assert_ne!(bad, &valid, "test mutation `{label}` must change payload");
            assert!(
                prepare_with_occt(bad, false).is_err(),
                "corrupt case `{label}` must fail closed when OCCT is absent"
            );
            assert!(
                prepare(bad).is_err(),
                "corrupt case `{label}` must fail closed in prepare()"
            );
        }
    }
}
