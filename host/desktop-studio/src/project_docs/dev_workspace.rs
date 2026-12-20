//! Fail-closed persistence for the DevSelfHost studio workspace
//! (`StudioSessionData::studio_docs` key `"dev_workspace"`).
//!
//! Two-phase atomic contract:
//! - [`capture`] serializes the live `DevWorkspaceState` public state into
//!   deterministic canonical JSON (`broadsword.dev_workspace` v1), returning
//!   `Ok(None)` when the workspace is untouched at fresh default state.
//! - [`prepare`] purely parses and fail-closed validates the payload without
//!   mutating [`DesktopStudioApp`], rejecting unknown versions, duplicate or
//!   unknown keys, non-integer indices, out-of-bounds cursors/selections,
//!   unsafe path components, and oversized counts or payloads.
//! - [`install`] / [`reset`] infallibly restore validated state or reset to
//!   defaults.
//! - [`dirty_digest`] computes a deterministic SHA-256 digest of the canonical
//!   persisted state, returning `Ok(None)` at default state.

use std::collections::BTreeMap;
use std::path::{Component, Path};

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::sha256::sha256;

use crate::DesktopStudioApp;
use crate::studio_shell::DevWorkspaceState;

/// Canonical `StudioSessionData::studio_docs` key for DevSelfHost state.
pub const DOC_KEY: &str = "dev_workspace";

/// Self-identifying format tag stored inside the JSON envelope.
pub const FORMAT_TAG: &str = "broadsword.dev_workspace";

/// Supported schema version for `"dev_workspace"` project documents.
pub const FORMAT_VERSION: u64 = 1;

/// Maximum accepted payload size (2 MiB, well below `session::MAX_DOCS_BYTES`).
pub const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

/// Maximum number of scanned crate paths permitted in a document.
pub const MAX_CRATES: usize = 4_096;

/// Maximum number of listed file paths permitted in a document.
pub const MAX_FILES: usize = 32_768;

/// Maximum number of editable buffer lines permitted (matches `DevWorkspaceState::select_file`).
pub const MAX_EDIT_LINES: usize = 32_768;

/// Maximum number of cached preview window lines permitted.
pub const MAX_PREVIEW_LINES: usize = 128;

/// Maximum number of captured command output lines permitted.
pub const MAX_OUTPUT_LINES: usize = 8_192;

const MAX_JSON_DEPTH: usize = 8;
const MAX_PATH_BYTES: usize = 1_024;
const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_QUERY_BYTES: usize = 1_024;
const MAX_COMMAND_BYTES: usize = 4_096;
const MAX_SAVE_ERROR_BYTES: usize = 4_096;

const ROOT_KEYS: &[&str] = &[
    "crates",
    "cursor_col",
    "cursor_line",
    "dirty",
    "edit_lines",
    "editing",
    "files",
    "format",
    "last_command",
    "last_exit_code",
    "last_match_line",
    "last_output_lines",
    "output_scroll",
    "preview_lines",
    "save_error",
    "search_query",
    "selected_crate_idx",
    "selected_file_idx",
    "show_output",
    "version",
];

/// Fully validated DevSelfHost workspace payload ready for infallible install.
#[derive(Debug, Clone)]
pub struct PreparedDevWorkspace {
    state: DevWorkspaceState,
}

impl PreparedDevWorkspace {
    /// Returns the validated [`DevWorkspaceState`] held by this prepared payload.
    #[must_use]
    pub fn state(&self) -> &DevWorkspaceState {
        &self.state
    }
}

/// Captures the DevSelfHost workspace state into canonical UTF-8 JSON.
///
/// Returns `Ok(None)` when `app.workspace.interactive.dev` is at its untouched
/// default state. Fails closed on invalid invariants or oversized payloads.
pub fn capture(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    let dev = &app.workspace.interactive.dev;
    if is_default(dev) {
        return Ok(None);
    }
    encode_dev_workspace(dev).map(Some)
}

/// Computes a deterministic SHA-256 digest of all persisted DevSelfHost state.
///
/// Returns `Ok(None)` when `app.workspace.interactive.dev` is at default state.
pub fn dirty_digest(app: &DesktopStudioApp) -> Result<Option<[u8; 32]>, String> {
    let dev = &app.workspace.interactive.dev;
    if is_default(dev) {
        return Ok(None);
    }
    let encoded = encode_dev_workspace(dev)?;
    Ok(Some(sha256(encoded.as_bytes())))
}

/// Pure, fail-closed parse and validation of a `"dev_workspace"` JSON payload.
///
/// Performs zero mutation of [`DesktopStudioApp`].
pub fn prepare(payload: &str) -> Result<PreparedDevWorkspace, String> {
    if payload.is_empty() {
        return Err("dev_workspace payload is empty".into());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "dev_workspace payload exceeds max size ({} > {MAX_PAYLOAD_BYTES} bytes)",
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
        .map_err(|e| format!("dev_workspace JSON parse failed: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "dev_workspace payload must be a JSON object".to_owned())?;
    check_exact_keys(obj, ROOT_KEYS, "dev_workspace root")?;

    let format = require_str(obj, "format")?;
    if format != FORMAT_TAG {
        return Err(format!(
            "unsupported dev_workspace format '{format}' (expected '{FORMAT_TAG}')"
        ));
    }
    let version = require_u64(obj, "version")?;
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported dev_workspace version {version} (expected {FORMAT_VERSION})"
        ));
    }

    let mut state = DevWorkspaceState::default();
    state.crates = require_string_vec(obj, "crates", MAX_CRATES, MAX_PATH_BYTES)?;
    state.selected_crate_idx = require_usize(obj, "selected_crate_idx")?;
    state.files = require_string_vec(obj, "files", MAX_FILES, MAX_PATH_BYTES)?;
    state.selected_file_idx = require_usize(obj, "selected_file_idx")?;
    state.preview_lines = require_string_vec(obj, "preview_lines", MAX_PREVIEW_LINES, MAX_LINE_BYTES)?;
    state.edit_lines = require_string_vec(obj, "edit_lines", MAX_EDIT_LINES, MAX_LINE_BYTES)?;
    state.cursor_line = require_usize(obj, "cursor_line")?;
    state.cursor_col = require_usize(obj, "cursor_col")?;
    state.search_query = require_bounded_string(obj, "search_query", MAX_QUERY_BYTES)?;
    state.last_match_line = require_opt_usize(obj, "last_match_line")?;
    state.editing = require_bool(obj, "editing")?;
    state.dirty = require_bool(obj, "dirty")?;
    state.show_output = require_bool(obj, "show_output")?;
    state.output_scroll = require_usize(obj, "output_scroll")?;
    state.last_command = require_bounded_string(obj, "last_command", MAX_COMMAND_BYTES)?;
    state.last_exit_code = require_opt_i32(obj, "last_exit_code")?;
    state.last_output_lines = require_string_vec(
        obj,
        "last_output_lines",
        MAX_OUTPUT_LINES,
        MAX_LINE_BYTES,
    )?;
    state.save_error = require_opt_bounded_string(obj, "save_error", MAX_SAVE_ERROR_BYTES)?;

    validate_state(&state)?;
    Ok(PreparedDevWorkspace { state })
}

/// Infallibly installs a validated [`PreparedDevWorkspace`] into
/// `app.workspace.interactive.dev`.
pub fn install(app: &mut DesktopStudioApp, prepared: PreparedDevWorkspace) {
    app.workspace.interactive.dev = prepared.state;
}

/// Infallibly resets `app.workspace.interactive.dev` to its untouched default state.
pub fn reset(app: &mut DesktopStudioApp) {
    app.workspace.interactive.dev = DevWorkspaceState::default();
}

fn is_default(dev: &DevWorkspaceState) -> bool {
    dev.crates.is_empty()
        && dev.selected_crate_idx == 0
        && dev.files.is_empty()
        && dev.selected_file_idx == 0
        && dev.preview_lines.is_empty()
        && dev.edit_lines.is_empty()
        && dev.cursor_line == 0
        && dev.cursor_col == 0
        && dev.search_query.is_empty()
        && dev.last_match_line.is_none()
        && !dev.editing
        && !dev.dirty
        && !dev.show_output
        && dev.output_scroll == 0
        && dev.last_command.is_empty()
        && dev.last_exit_code.is_none()
        && dev.last_output_lines.is_empty()
        && dev.save_error.is_none()
}

fn encode_dev_workspace(dev: &DevWorkspaceState) -> Result<String, String> {
    validate_state(dev)?;

    let mut root = BTreeMap::new();
    root.insert("format".to_owned(), JsonValue::String(FORMAT_TAG.to_owned()));
    root.insert(
        "version".to_owned(),
        JsonValue::Int(i64::try_from(FORMAT_VERSION).map_err(|_| "format version overflow")?),
    );
    root.insert("crates".to_owned(), strings_to_json(&dev.crates));
    root.insert(
        "selected_crate_idx".to_owned(),
        usize_to_json(dev.selected_crate_idx, "selected_crate_idx")?,
    );
    root.insert("files".to_owned(), strings_to_json(&dev.files));
    root.insert(
        "selected_file_idx".to_owned(),
        usize_to_json(dev.selected_file_idx, "selected_file_idx")?,
    );
    root.insert(
        "preview_lines".to_owned(),
        strings_to_json(&dev.preview_lines),
    );
    root.insert("edit_lines".to_owned(), strings_to_json(&dev.edit_lines));
    root.insert(
        "cursor_line".to_owned(),
        usize_to_json(dev.cursor_line, "cursor_line")?,
    );
    root.insert(
        "cursor_col".to_owned(),
        usize_to_json(dev.cursor_col, "cursor_col")?,
    );
    root.insert(
        "search_query".to_owned(),
        JsonValue::String(dev.search_query.clone()),
    );
    root.insert(
        "last_match_line".to_owned(),
        opt_usize_to_json(dev.last_match_line, "last_match_line")?,
    );
    root.insert("editing".to_owned(), JsonValue::Bool(dev.editing));
    root.insert("dirty".to_owned(), JsonValue::Bool(dev.dirty));
    root.insert("show_output".to_owned(), JsonValue::Bool(dev.show_output));
    root.insert(
        "output_scroll".to_owned(),
        usize_to_json(dev.output_scroll, "output_scroll")?,
    );
    root.insert(
        "last_command".to_owned(),
        JsonValue::String(dev.last_command.clone()),
    );
    root.insert(
        "last_exit_code".to_owned(),
        match dev.last_exit_code {
            Some(code) => JsonValue::Int(i64::from(code)),
            None => JsonValue::Null,
        },
    );
    root.insert(
        "last_output_lines".to_owned(),
        strings_to_json(&dev.last_output_lines),
    );
    root.insert(
        "save_error".to_owned(),
        match &dev.save_error {
            Some(err) => JsonValue::String(err.clone()),
            None => JsonValue::Null,
        },
    );

    let encoded = to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("dev_workspace JSON encode failed: {e}"))?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "dev_workspace document exceeds max size ({} > {MAX_PAYLOAD_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(encoded)
}

fn validate_state(dev: &DevWorkspaceState) -> Result<(), String> {
    validate_rel_paths(&dev.crates, "crates", MAX_CRATES)?;
    validate_rel_paths(&dev.files, "files", MAX_FILES)?;
    validate_lines(&dev.preview_lines, "preview_lines", MAX_PREVIEW_LINES)?;
    validate_lines(&dev.edit_lines, "edit_lines", MAX_EDIT_LINES)?;
    validate_lines(&dev.last_output_lines, "last_output_lines", MAX_OUTPUT_LINES)?;

    if dev.search_query.len() > MAX_QUERY_BYTES {
        return Err(format!(
            "dev_workspace `search_query` exceeds {MAX_QUERY_BYTES} bytes"
        ));
    }
    if dev.last_command.len() > MAX_COMMAND_BYTES {
        return Err(format!(
            "dev_workspace `last_command` exceeds {MAX_COMMAND_BYTES} bytes"
        ));
    }
    if let Some(err) = &dev.save_error
        && err.len() > MAX_SAVE_ERROR_BYTES
    {
        return Err(format!(
            "dev_workspace `save_error` exceeds {MAX_SAVE_ERROR_BYTES} bytes"
        ));
    }

    if dev.crates.is_empty() {
        if dev.selected_crate_idx != 0 {
            return Err(format!(
                "dev_workspace `selected_crate_idx` ({}) must be 0 when crates list is empty",
                dev.selected_crate_idx
            ));
        }
    } else if dev.selected_crate_idx >= dev.crates.len() {
        return Err(format!(
            "dev_workspace `selected_crate_idx` ({}) out of bounds for {} crates",
            dev.selected_crate_idx,
            dev.crates.len()
        ));
    }

    if dev.files.is_empty() {
        if dev.selected_file_idx != 0 {
            return Err(format!(
                "dev_workspace `selected_file_idx` ({}) must be 0 when files list is empty",
                dev.selected_file_idx
            ));
        }
    } else if dev.selected_file_idx >= dev.files.len() {
        return Err(format!(
            "dev_workspace `selected_file_idx` ({}) out of bounds for {} files",
            dev.selected_file_idx,
            dev.files.len()
        ));
    }

    if dev.edit_lines.is_empty() {
        if dev.cursor_line != 0 || dev.cursor_col != 0 {
            return Err(format!(
                "dev_workspace cursor ({}, {}) must be (0, 0) when edit_lines is empty",
                dev.cursor_line, dev.cursor_col
            ));
        }
        if let Some(line) = dev.last_match_line {
            return Err(format!(
                "dev_workspace `last_match_line` ({line}) out of bounds when edit_lines is empty"
            ));
        }
    } else {
        if dev.cursor_line >= dev.edit_lines.len() {
            return Err(format!(
                "dev_workspace `cursor_line` ({}) out of bounds for {} edit_lines",
                dev.cursor_line,
                dev.edit_lines.len()
            ));
        }
        let line = &dev.edit_lines[dev.cursor_line];
        if dev.cursor_col > line.len() || !line.is_char_boundary(dev.cursor_col) {
            return Err(format!(
                "dev_workspace `cursor_col` ({}) invalid for line {} (len {})",
                dev.cursor_col,
                dev.cursor_line,
                line.len()
            ));
        }
        if let Some(match_line) = dev.last_match_line
            && match_line >= dev.edit_lines.len()
        {
            return Err(format!(
                "dev_workspace `last_match_line` ({match_line}) out of bounds for {} edit_lines",
                dev.edit_lines.len()
            ));
        }
    }

    if dev.last_output_lines.is_empty() {
        if dev.output_scroll != 0 {
            return Err(format!(
                "dev_workspace `output_scroll` ({}) must be 0 when last_output_lines is empty",
                dev.output_scroll
            ));
        }
    } else if dev.output_scroll >= dev.last_output_lines.len() {
        return Err(format!(
            "dev_workspace `output_scroll` ({}) out of bounds for {} output lines",
            dev.output_scroll,
            dev.last_output_lines.len()
        ));
    }

    Ok(())
}

fn validate_rel_paths(paths: &[String], field: &str, max_count: usize) -> Result<(), String> {
    if paths.len() > max_count {
        return Err(format!(
            "dev_workspace `{field}` count ({}) exceeds max ({max_count})",
            paths.len()
        ));
    }
    for (idx, path) in paths.iter().enumerate() {
        if path.is_empty() {
            return Err(format!("dev_workspace `{field}[{idx}]` must not be empty"));
        }
        if path.len() > MAX_PATH_BYTES {
            return Err(format!(
                "dev_workspace `{field}[{idx}]` exceeds {MAX_PATH_BYTES} bytes"
            ));
        }
        if path.contains('\0') {
            return Err(format!(
                "dev_workspace `{field}[{idx}]` contains NUL byte"
            ));
        }
        let has_unsafe = Path::new(path).components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) || path.split(['/', '\\']).any(|seg| seg == "..");
        if has_unsafe {
            return Err(format!(
                "dev_workspace `{field}[{idx}]` contains unsafe path component: '{path}'"
            ));
        }
    }
    Ok(())
}

fn validate_lines(lines: &[String], field: &str, max_count: usize) -> Result<(), String> {
    if lines.len() > max_count {
        return Err(format!(
            "dev_workspace `{field}` count ({}) exceeds max ({max_count})",
            lines.len()
        ));
    }
    for (idx, line) in lines.iter().enumerate() {
        if line.len() > MAX_LINE_BYTES {
            return Err(format!(
                "dev_workspace `{field}[{idx}]` exceeds {MAX_LINE_BYTES} bytes"
            ));
        }
    }
    Ok(())
}

fn strings_to_json(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn usize_to_json(value: usize, field: &str) -> Result<JsonValue, String> {
    i64::try_from(value)
        .map(JsonValue::Int)
        .map_err(|_| format!("dev_workspace `{field}` ({value}) overflows i64"))
}

fn opt_usize_to_json(value: Option<usize>, field: &str) -> Result<JsonValue, String> {
    match value {
        Some(v) => usize_to_json(v, field),
        None => Ok(JsonValue::Null),
    }
}

fn check_exact_keys(
    obj: &BTreeMap<String, JsonValue>,
    expected: &[&str],
    context: &str,
) -> Result<(), String> {
    for key in obj.keys() {
        if !expected.contains(&key.as_str()) {
            return Err(format!("unknown key '{key}' in {context}"));
        }
    }
    for key in expected {
        if !obj.contains_key(*key) {
            return Err(format!("missing required key '{key}' in {context}"));
        }
    }
    Ok(())
}

fn require_str<'a>(obj: &'a BTreeMap<String, JsonValue>, key: &str) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("dev_workspace `{key}` must be a string"))
}

fn require_bounded_string(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    max_bytes: usize,
) -> Result<String, String> {
    let s = require_str(obj, key)?;
    if s.len() > max_bytes {
        return Err(format!("dev_workspace `{key}` exceeds {max_bytes} bytes"));
    }
    Ok(s.to_owned())
}

fn require_opt_bounded_string(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    match obj.get(key) {
        Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(s)) => {
            if s.len() > max_bytes {
                return Err(format!("dev_workspace `{key}` exceeds {max_bytes} bytes"));
            }
            Ok(Some(s.clone()))
        }
        _ => Err(format!("dev_workspace `{key}` must be a string or null")),
    }
}

fn require_bool(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<bool, String> {
    obj.get(key)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| format!("dev_workspace `{key}` must be a boolean"))
}

fn require_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, String> {
    obj.get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("dev_workspace `{key}` must be a non-negative integer"))
}

fn require_usize(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<usize, String> {
    let v = require_u64(obj, key)?;
    usize::try_from(v).map_err(|_| format!("dev_workspace `{key}` ({v}) overflows usize"))
}

fn require_opt_usize(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<usize>, String> {
    match obj.get(key) {
        Some(JsonValue::Null) => Ok(None),
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| {
                format!("dev_workspace `{key}` must be a non-negative integer or null")
            })?;
            usize::try_from(n)
                .map(Some)
                .map_err(|_| format!("dev_workspace `{key}` ({n}) overflows usize"))
        }
        None => Err(format!("missing required key '{key}'")),
    }
}

fn require_opt_i32(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Option<i32>, String> {
    match obj.get(key) {
        Some(JsonValue::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| format!("dev_workspace `{key}` must be an integer or null"))?;
            i32::try_from(n)
                .map(Some)
                .map_err(|_| format!("dev_workspace `{key}` ({n}) out of i32 range"))
        }
        None => Err(format!("missing required key '{key}'")),
    }
}

fn require_string_vec(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    max_count: usize,
    max_item_bytes: usize,
) -> Result<Vec<String>, String> {
    let items = obj
        .get(key)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("dev_workspace `{key}` must be an array of strings"))?;
    if items.len() > max_count {
        return Err(format!(
            "dev_workspace `{key}` count ({}) exceeds max ({max_count})",
            items.len()
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let s = item
            .as_str()
            .ok_or_else(|| format!("dev_workspace `{key}[{idx}]` must be a string"))?;
        if s.len() > max_item_bytes {
            return Err(format!(
                "dev_workspace `{key}[{idx}]` exceeds {max_item_bytes} bytes"
            ));
        }
        out.push(s.to_owned());
    }
    Ok(out)
}
