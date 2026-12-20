//! Fail-closed persistence for the EDA Studio workspace and full `.bspcb2` PCB
//! board document (`StudioSessionData::studio_docs` key `"eda_board"`).
//!
//! Uses a two-phase atomic contract matching sibling `project_docs` modules:
//! - [`capture`] serializes `app.workspace.interactive.eda` and
//!   `app.eda_board_doc` into deterministic canonical JSON, returning `Ok(None)`
//!   when both are at their fresh untouched defaults.
//! - [`prepare`] purely parses and fail-closed validates the payload without
//!   mutating [`DesktopStudioApp`].
//! - [`install`] and [`reset`] infallibly restore validated state (or defaults)
//!   into [`DesktopStudioApp`].
//! - [`dirty_digest`] computes a lightweight deterministic SHA-256 digest of
//!   persisted EDA state, returning `Ok(None)` when untouched.
//!
//! The `"eda_board"` key is distinct from the unmanaged legacy `"eda"` key.

use std::collections::{BTreeMap, BTreeSet};

use asset_db::sha256_hex;
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::sha256::sha256;

use crate::DesktopStudioApp;
use crate::eda_board_doc::EdaBoardDocument;
use crate::studio_shell::{EdaPad, EdaStudioState};

/// Canonical `StudioSessionData::studio_docs` key (distinct from unmanaged `"eda"`).
pub const DOC_KEY: &str = "eda_board";

/// Self-identifying format tag stored inside the JSON envelope.
pub const FORMAT_TAG: &str = "broadsword.eda_board";

/// Supported schema version for `"eda_board"` project documents.
pub const FORMAT_VERSION: u64 = 1;

/// Maximum accepted payload size (4 MiB, bounded comfortably below `session::MAX_DOCS_BYTES`).
pub const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

const MAX_JSON_DEPTH: usize = 16;
const MAX_GRID_DIM: usize = 256;
const MAX_GRID_CELLS: usize = 16_384;
const MAX_PADS: usize = 1024;
const MAX_STRING_BYTES: usize = 1024;
const MAX_METRIC_COUNT: usize = 1_000_000;
const MAX_GERBER_BYTES: usize = 256 << 20;

const ROOT_KEYS: &[&str] = &["board_doc_bspcb2", "format", "interactive", "version"];
const INTERACTIVE_KEYS: &[&str] = &[
    "active_layer",
    "bottom_copper",
    "drc_engine",
    "drc_summary",
    "drc_violations",
    "height",
    "last_gerber_bytes",
    "pads",
    "top_copper",
    "width",
];
const PAD_KEYS: &[&str] = &["label", "net", "x", "y"];

/// Fully validated EDA Studio interactive state and optional `.bspcb2` board
/// document ready for infallible installation into [`DesktopStudioApp`].
#[derive(Clone, Debug)]
pub struct PreparedEdaBoard {
    eda: EdaStudioState,
    board_doc: Option<EdaBoardDocument>,
}

impl PreparedEdaBoard {
    /// Returns the validated interactive 16x10 (or custom-grid) EDA state.
    #[must_use]
    pub fn eda_state(&self) -> &EdaStudioState {
        &self.eda
    }

    /// Returns the validated `.bspcb2` board document, if present.
    #[must_use]
    pub fn board_doc(&self) -> Option<&EdaBoardDocument> {
        self.board_doc.as_ref()
    }
}

/// Captures `app.workspace.interactive.eda` and `app.eda_board_doc` into a
/// deterministic, versioned UTF-8 JSON payload.
///
/// Returns `Ok(None)` when BOTH interactive EDA state is at its untouched
/// default AND `app.eda_board_doc` is `None`.
pub fn capture(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    let eda = &app.workspace.interactive.eda;
    let board_doc = app.eda_board_doc();
    if board_doc.is_none() && eda_state_is_default(eda) {
        return Ok(None);
    }
    let encoded = encode_eda_board(eda, board_doc)?;
    Ok(Some(encoded))
}

/// Pure, fail-closed parser and validator for `"eda_board"` payloads.
/// Performs zero mutation of [`DesktopStudioApp`].
pub fn prepare(payload: &str) -> Result<PreparedEdaBoard, String> {
    if payload.is_empty() {
        return Err("eda_board payload is empty".into());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "eda_board payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            payload.len()
        ));
    }

    let root = parse_json_with_options(
        payload,
        JsonOptions::strict(MAX_PAYLOAD_BYTES, MAX_JSON_DEPTH),
    )
    .map_err(|e| format!("malformed eda_board JSON: {e}"))?;
    let root_obj = require_exact_object(&root, ROOT_KEYS, "root")?;

    let format = root_obj
        .get("format")
        .and_then(JsonValue::as_str)
        .ok_or("eda_board missing string `format`")?;
    if format != FORMAT_TAG {
        return Err(format!(
            "unsupported eda_board format `{format}` (expected `{FORMAT_TAG}`)"
        ));
    }

    let version = root_obj
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or("eda_board missing integer `version`")?;
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported eda_board version {version} (expected {FORMAT_VERSION})"
        ));
    }

    let eda = parse_interactive(
        root_obj
            .get("interactive")
            .ok_or("eda_board missing `interactive`")?,
    )?;

    let board_doc = match root_obj
        .get("board_doc_bspcb2")
        .ok_or("eda_board missing `board_doc_bspcb2`")?
    {
        JsonValue::Null => None,
        JsonValue::String(text) => {
            if text.is_empty() || text.len() > MAX_PAYLOAD_BYTES {
                return Err(format!(
                    "eda_board `board_doc_bspcb2` length {} out of bounds (1..={MAX_PAYLOAD_BYTES})",
                    text.len()
                ));
            }
            let doc = EdaBoardDocument::decode_bspcb2(text)
                .map_err(|e| format!("invalid eda_board board document: {e}"))?;
            Some(doc)
        }
        _ => return Err("eda_board `board_doc_bspcb2` must be a string or null".into()),
    };

    Ok(PreparedEdaBoard { eda, board_doc })
}

/// Infallibly installs a validated [`PreparedEdaBoard`] into [`DesktopStudioApp`],
/// restoring both `app.workspace.interactive.eda` and `app.eda_board_doc`.
pub fn install(app: &mut DesktopStudioApp, prepared: PreparedEdaBoard) {
    let copper_rev = copper_revision(&prepared.eda);
    app.workspace.interactive.eda = prepared.eda;
    app.set_eda_board_doc(prepared.board_doc);
    app.saved_copper = Some(copper_rev);
    app.mark_eda_doc_saved();
}

/// Resets both interactive EDA state and `app.eda_board_doc` to clean defaults.
pub fn reset(app: &mut DesktopStudioApp) {
    app.workspace.interactive.eda = EdaStudioState::default();
    app.set_eda_board_doc(None);
    app.saved_copper = None;
    app.mark_eda_doc_saved();
}

/// Computes a lightweight deterministic SHA-256 digest of all persisted EDA
/// state, returning `Ok(None)` when both interactive EDA and `eda_board_doc`
/// are at their untouched defaults.
pub fn dirty_digest(app: &DesktopStudioApp) -> Result<Option<[u8; 32]>, String> {
    let eda = &app.workspace.interactive.eda;
    let board_doc = app.eda_board_doc();
    if board_doc.is_none() && eda_state_is_default(eda) {
        return Ok(None);
    }

    validate_eda_state(eda)?;

    let mut bytes = Vec::with_capacity(
        128 + eda.top_copper.len()
            + eda.bottom_copper.len()
            + eda.drc_summary.len()
            + eda.drc_engine.len(),
    );
    bytes.extend_from_slice(&(eda.width as u64).to_le_bytes());
    bytes.extend_from_slice(&(eda.height as u64).to_le_bytes());
    bytes.push(eda.active_layer);
    bytes.extend_from_slice(&(eda.drc_violations as u64).to_le_bytes());
    bytes.extend_from_slice(&(eda.last_gerber_bytes as u64).to_le_bytes());
    write_len_prefixed(&mut bytes, eda.drc_summary.as_bytes());
    write_len_prefixed(&mut bytes, eda.drc_engine.as_bytes());

    bytes.extend_from_slice(&(eda.pads.len() as u64).to_le_bytes());
    for pad in &eda.pads {
        bytes.extend_from_slice(&(pad.x as u64).to_le_bytes());
        bytes.extend_from_slice(&(pad.y as u64).to_le_bytes());
        bytes.push(pad.net);
        write_len_prefixed(&mut bytes, pad.label.as_bytes());
    }

    bytes.extend_from_slice(&(eda.top_copper.len() as u64).to_le_bytes());
    for &c in &eda.top_copper {
        bytes.push(u8::from(c));
    }
    bytes.extend_from_slice(&(eda.bottom_copper.len() as u64).to_le_bytes());
    for &c in &eda.bottom_copper {
        bytes.push(u8::from(c));
    }

    match board_doc {
        Some(doc) => {
            bytes.push(1);
            let rev = doc.revision_sha256()?;
            write_len_prefixed(&mut bytes, rev.as_bytes());
        }
        None => bytes.push(0),
    }

    Ok(Some(sha256(&bytes)))
}

fn write_len_prefixed(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(data);
}

fn eda_state_is_default(eda: &EdaStudioState) -> bool {
    let default = EdaStudioState::default();
    eda.width == default.width
        && eda.height == default.height
        && eda.active_layer == default.active_layer
        && eda.top_copper == default.top_copper
        && eda.bottom_copper == default.bottom_copper
        && eda.drc_violations == default.drc_violations
        && eda.drc_summary == default.drc_summary
        && eda.drc_engine == default.drc_engine
        && eda.last_gerber_bytes == default.last_gerber_bytes
        && eda.pads.len() == default.pads.len()
        && eda
            .pads
            .iter()
            .zip(&default.pads)
            .all(|(a, b)| a.x == b.x && a.y == b.y && a.net == b.net && a.label == b.label)
}

fn validate_string(value: &str, name: &str) -> Result<(), String> {
    if value.len() > MAX_STRING_BYTES {
        return Err(format!(
            "eda_board `{name}` length {} exceeds limit {MAX_STRING_BYTES}",
            value.len()
        ));
    }
    if value.bytes().any(|b| b == 0) {
        return Err(format!("eda_board `{name}` contains NUL byte"));
    }
    Ok(())
}

fn validate_eda_state(eda: &EdaStudioState) -> Result<(), String> {
    if eda.width == 0 || eda.width > MAX_GRID_DIM || eda.height == 0 || eda.height > MAX_GRID_DIM {
        return Err(format!(
            "eda_board grid dimensions {}x{} out of range (must be 1..={MAX_GRID_DIM})",
            eda.width, eda.height
        ));
    }
    let cell_count = eda
        .width
        .checked_mul(eda.height)
        .filter(|&n| n <= MAX_GRID_CELLS)
        .ok_or_else(|| format!("eda_board grid cell count exceeds limit ({MAX_GRID_CELLS})"))?;
    if eda.active_layer > 1 {
        return Err(format!(
            "eda_board active_layer {} out of range (expected 0 or 1)",
            eda.active_layer
        ));
    }
    if eda.top_copper.len() != cell_count {
        return Err(format!(
            "eda_board top_copper length {} does not match grid {}x{} ({cell_count})",
            eda.top_copper.len(),
            eda.width,
            eda.height
        ));
    }
    if eda.bottom_copper.len() != cell_count {
        return Err(format!(
            "eda_board bottom_copper length {} does not match grid {}x{} ({cell_count})",
            eda.bottom_copper.len(),
            eda.width,
            eda.height
        ));
    }
    if eda.pads.len() > MAX_PADS {
        return Err(format!(
            "eda_board pad count {} exceeds limit {MAX_PADS}",
            eda.pads.len()
        ));
    }
    let mut seen_pads = BTreeSet::new();
    for (idx, pad) in eda.pads.iter().enumerate() {
        if pad.x >= eda.width || pad.y >= eda.height {
            return Err(format!(
                "eda_board pad[{idx}] ({}, {}) out of bounds for grid {}x{}",
                pad.x, pad.y, eda.width, eda.height
            ));
        }
        if !seen_pads.insert((pad.x, pad.y)) {
            return Err(format!(
                "eda_board duplicate pad coordinate ({}, {})",
                pad.x, pad.y
            ));
        }
        validate_string(&pad.label, "pad.label")?;
        let cell_idx = pad.y * eda.width + pad.x;
        if eda.top_copper[cell_idx] || eda.bottom_copper[cell_idx] {
            return Err(format!(
                "eda_board copper trace overlaps pad[{idx}] at ({}, {})",
                pad.x, pad.y
            ));
        }
    }
    if eda.drc_violations > MAX_METRIC_COUNT {
        return Err(format!(
            "eda_board drc_violations {} exceeds limit {MAX_METRIC_COUNT}",
            eda.drc_violations
        ));
    }
    if eda.last_gerber_bytes > MAX_GERBER_BYTES {
        return Err(format!(
            "eda_board last_gerber_bytes {} exceeds limit {MAX_GERBER_BYTES}",
            eda.last_gerber_bytes
        ));
    }
    validate_string(&eda.drc_summary, "drc_summary")?;
    validate_string(&eda.drc_engine, "drc_engine")?;
    Ok(())
}

fn copper_bits(grid: &[bool]) -> String {
    grid.iter().map(|&v| if v { '1' } else { '0' }).collect()
}

fn copper_revision(eda: &EdaStudioState) -> String {
    let mut combined = String::with_capacity(eda.top_copper.len() + eda.bottom_copper.len());
    for &c in &eda.top_copper {
        combined.push(if c { '1' } else { '0' });
    }
    for &c in &eda.bottom_copper {
        combined.push(if c { '1' } else { '0' });
    }
    sha256_hex(combined.as_bytes())
}

fn parse_copper_bits(raw: &str, expected_len: usize, name: &str) -> Result<Vec<bool>, String> {
    if raw.len() != expected_len {
        return Err(format!(
            "eda_board `{name}` length {} does not match grid cell count {expected_len}",
            raw.len()
        ));
    }
    let mut out = Vec::with_capacity(expected_len);
    for (idx, b) in raw.bytes().enumerate() {
        match b {
            b'0' => out.push(false),
            b'1' => out.push(true),
            _ => {
                return Err(format!(
                    "eda_board `{name}` contains invalid copper character at index {idx}"
                ));
            }
        }
    }
    Ok(out)
}

fn encode_eda_board(
    eda: &EdaStudioState,
    board_doc: Option<&EdaBoardDocument>,
) -> Result<String, String> {
    validate_eda_state(eda)?;

    let pads_json = eda
        .pads
        .iter()
        .map(|pad| {
            let mut pad_obj = BTreeMap::new();
            pad_obj.insert("x".into(), JsonValue::Int(pad.x as i64));
            pad_obj.insert("y".into(), JsonValue::Int(pad.y as i64));
            pad_obj.insert("net".into(), JsonValue::Int(i64::from(pad.net)));
            pad_obj.insert("label".into(), JsonValue::String(pad.label.clone()));
            JsonValue::Object(pad_obj)
        })
        .collect();

    let mut interactive_obj = BTreeMap::new();
    interactive_obj.insert("width".into(), JsonValue::Int(eda.width as i64));
    interactive_obj.insert("height".into(), JsonValue::Int(eda.height as i64));
    interactive_obj.insert(
        "active_layer".into(),
        JsonValue::Int(i64::from(eda.active_layer)),
    );
    interactive_obj.insert("pads".into(), JsonValue::Array(pads_json));
    interactive_obj.insert(
        "top_copper".into(),
        JsonValue::String(copper_bits(&eda.top_copper)),
    );
    interactive_obj.insert(
        "bottom_copper".into(),
        JsonValue::String(copper_bits(&eda.bottom_copper)),
    );
    interactive_obj.insert(
        "drc_violations".into(),
        JsonValue::Int(eda.drc_violations as i64),
    );
    interactive_obj.insert(
        "drc_summary".into(),
        JsonValue::String(eda.drc_summary.clone()),
    );
    interactive_obj.insert(
        "drc_engine".into(),
        JsonValue::String(eda.drc_engine.clone()),
    );
    interactive_obj.insert(
        "last_gerber_bytes".into(),
        JsonValue::Int(eda.last_gerber_bytes as i64),
    );

    let board_doc_val = match board_doc {
        Some(doc) => {
            let encoded = doc.encode_bspcb2()?;
            if encoded.is_empty() || encoded.len() > MAX_PAYLOAD_BYTES {
                return Err(format!(
                    "eda_board encoded `.bspcb2` length {} out of bounds (1..={MAX_PAYLOAD_BYTES})",
                    encoded.len()
                ));
            }
            JsonValue::String(encoded)
        }
        None => JsonValue::Null,
    };

    let mut root = BTreeMap::new();
    root.insert("format".into(), JsonValue::String(FORMAT_TAG.into()));
    root.insert("version".into(), JsonValue::Int(FORMAT_VERSION as i64));
    root.insert("interactive".into(), JsonValue::Object(interactive_obj));
    root.insert("board_doc_bspcb2".into(), board_doc_val);

    let encoded = to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("failed to encode eda_board JSON: {e}"))?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "encoded eda_board payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(encoded)
}

fn require_exact_object<'a>(
    val: &'a JsonValue,
    expected_keys: &[&str],
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let map = val
        .as_object()
        .ok_or_else(|| format!("eda_board `{context}` must be a JSON object"))?;
    for &key in expected_keys {
        if !map.contains_key(key) {
            return Err(format!(
                "eda_board `{context}` missing required field `{key}`"
            ));
        }
    }
    for key in map.keys() {
        if !expected_keys.contains(&key.as_str()) {
            return Err(format!(
                "eda_board `{context}` contains unknown field `{key}`"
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
        .ok_or_else(|| format!("eda_board field `{key}` must be a non-negative integer"))?;
    let val = usize::try_from(raw)
        .map_err(|_| format!("eda_board field `{key}` value {raw} overflows usize"))?;
    if val > max {
        return Err(format!(
            "eda_board field `{key}` value {val} exceeds limit {max}"
        ));
    }
    Ok(val)
}

fn require_strict_u8(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    max: u8,
) -> Result<u8, String> {
    let raw = map
        .get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("eda_board field `{key}` must be a non-negative integer"))?;
    let val = u8::try_from(raw)
        .map_err(|_| format!("eda_board field `{key}` value {raw} overflows u8"))?;
    if val > max {
        return Err(format!(
            "eda_board field `{key}` value {val} exceeds limit {max}"
        ));
    }
    Ok(val)
}

fn require_string<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<&'a str, String> {
    let value = map
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("eda_board field `{key}` must be a string"))?;
    validate_string(value, key)?;
    Ok(value)
}

fn parse_interactive(val: &JsonValue) -> Result<EdaStudioState, String> {
    let map = require_exact_object(val, INTERACTIVE_KEYS, "interactive")?;

    let width = require_strict_usize(map, "width", MAX_GRID_DIM)?;
    let height = require_strict_usize(map, "height", MAX_GRID_DIM)?;
    if width == 0 || height == 0 {
        return Err(format!(
            "eda_board grid dimensions {width}x{height} must be non-zero"
        ));
    }
    let cell_count = width
        .checked_mul(height)
        .filter(|&n| n <= MAX_GRID_CELLS)
        .ok_or_else(|| format!("eda_board grid cell count exceeds limit ({MAX_GRID_CELLS})"))?;

    let active_layer = require_strict_u8(map, "active_layer", 1)?;
    let top_copper = parse_copper_bits(require_string(map, "top_copper")?, cell_count, "top_copper")?;
    let bottom_copper = parse_copper_bits(
        require_string(map, "bottom_copper")?,
        cell_count,
        "bottom_copper",
    )?;

    let pads_arr = map
        .get("pads")
        .and_then(JsonValue::as_array)
        .ok_or("eda_board `pads` must be an array")?;
    if pads_arr.len() > MAX_PADS {
        return Err(format!(
            "eda_board pad count {} exceeds limit {MAX_PADS}",
            pads_arr.len()
        ));
    }
    let mut pads = Vec::with_capacity(pads_arr.len());
    for (idx, item) in pads_arr.iter().enumerate() {
        let pad_map = require_exact_object(item, PAD_KEYS, &format!("pads[{idx}]"))?;
        let x = require_strict_usize(pad_map, "x", width - 1)?;
        let y = require_strict_usize(pad_map, "y", height - 1)?;
        let net = require_strict_u8(pad_map, "net", u8::MAX)?;
        let label = require_string(pad_map, "label")?.to_owned();
        pads.push(EdaPad { x, y, net, label });
    }

    let drc_violations = require_strict_usize(map, "drc_violations", MAX_METRIC_COUNT)?;
    let drc_summary = require_string(map, "drc_summary")?.to_owned();
    let drc_engine = require_string(map, "drc_engine")?.to_owned();
    let last_gerber_bytes = require_strict_usize(map, "last_gerber_bytes", MAX_GERBER_BYTES)?;

    let eda = EdaStudioState {
        width,
        height,
        active_layer,
        pads,
        top_copper,
        bottom_copper,
        drc_violations,
        drc_summary,
        drc_engine,
        last_gerber_bytes,
    };
    validate_eda_state(&eda)?;
    Ok(eda)
}
