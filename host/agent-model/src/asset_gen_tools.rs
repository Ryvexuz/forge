//! Backend-agnostic MCP tool surface over [`agent_api::asset_gen::AssetGenRegistry`].
//!
//! Advertises one compact multiplexed tool (`asset_gen`) in `tools/list` and also accepts the
//! seven individual tool names (`asset_generate_image`, `asset_edit_image`, `asset_image_to_3d`,
//! `asset_remove_bg`, `asset_job_status`, `asset_cancel_job`, `asset_provider_health`) as direct
//! `tools/call` aliases, with:
//! - strict JSON Schema definitions compatible with [`crate::mcp::tool_specs`],
//! - strict RFC 4648 base64 encoding/decoding without extra crate dependencies,
//! - `out_root`-sandboxed path validation for both `save_rel_path` and `source_path`
//!   (rejects `..`, absolute paths, root/prefix components, backslashes, and symlinks
//!   anywhere along the path; creates missing parent directories safely on write),
//! - one staged file set per generation, with checked replacement and recovery on error,
//! - structured JSON responses and actionable offline/provider errors that never crash
//!   the MCP server.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use agent_api::asset_gen::{
    AssetGenArtifact, AssetGenError, AssetGenErrorKind, AssetGenJobId, AssetGenJobStatus,
    AssetGenRegistry, AssetGenResponse, EditImageRequest, FallbackPolicy, GenerateImageRequest,
    ImageTo3dRequest, RemoveBgRequest,
};
use agent_api::mcp::{INVALID_PARAMS, json_obj};
use agent_api::{JsonValue, PermissionScope};

use crate::mcp::{POLICY_DENIED, ToolError};

/// Tool name: multiplexed asset-generation tool advertised in `tools/list`.
pub const TOOL_ASSET_GEN: &str = "asset_gen";
/// Tool name: text-to-image generation.
pub const TOOL_GENERATE_IMAGE: &str = "asset_generate_image";
/// Tool name: prompt-guided image editing / inpainting.
pub const TOOL_EDIT_IMAGE: &str = "asset_edit_image";
/// Tool name: image-to-3D mesh reconstruction.
pub const TOOL_IMAGE_TO_3D: &str = "asset_image_to_3d";
/// Tool name: background removal.
pub const TOOL_REMOVE_BG: &str = "asset_remove_bg";
/// Tool name: read-only job status polling.
pub const TOOL_JOB_STATUS: &str = "asset_job_status";
/// Tool name: cancel a queued/running job.
pub const TOOL_CANCEL_JOB: &str = "asset_cancel_job";
/// Tool name: read-only provider registry and health probe.
pub const TOOL_PROVIDER_HEALTH: &str = "asset_provider_health";

/// Canonical list of all seven `op` values accepted by [`TOOL_ASSET_GEN`].
pub const ASSET_GEN_OPS: &[&str] = &[
    "generate_image",
    "edit_image",
    "image_to_3d",
    "remove_bg",
    "job_status",
    "cancel_job",
    "health",
];

/// Canonical list of all seven asset-generation direct alias MCP tool names.
pub const ASSET_GEN_TOOLS: &[&str] = &[
    TOOL_GENERATE_IMAGE,
    TOOL_EDIT_IMAGE,
    TOOL_IMAGE_TO_3D,
    TOOL_REMOVE_BG,
    TOOL_JOB_STATUS,
    TOOL_CANCEL_JOB,
    TOOL_PROVIDER_HEALTH,
];

/// Maximum allowed byte size when reading `source_path` from disk.
pub const MAX_SOURCE_IMAGE_BYTES: usize = 16 * 1024 * 1024;

const DEFAULT_IMAGE_WIDTH: u32 = 512;
const DEFAULT_IMAGE_HEIGHT: u32 = 512;
const DEFAULT_IMAGE_FORMAT: &str = "png";
const DEFAULT_EDIT_STRENGTH: f32 = 0.75;
const DEFAULT_MESH_FORMAT: &str = "glb";

const BASE64_TABLE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns `true` if `tool_name` is [`TOOL_ASSET_GEN`] or one of the seven direct aliases.
pub fn is_asset_gen_tool(tool_name: &str) -> bool {
    tool_name == TOOL_ASSET_GEN || ASSET_GEN_TOOLS.contains(&tool_name)
}

/// Maps a multiplexed [`TOOL_ASSET_GEN`] `op` value to its canonical alias tool name.
pub fn op_tool_name(op: &str) -> Option<&'static str> {
    match op {
        "generate_image" => Some(TOOL_GENERATE_IMAGE),
        "edit_image" => Some(TOOL_EDIT_IMAGE),
        "image_to_3d" => Some(TOOL_IMAGE_TO_3D),
        "remove_bg" => Some(TOOL_REMOVE_BG),
        "job_status" => Some(TOOL_JOB_STATUS),
        "cancel_job" => Some(TOOL_CANCEL_JOB),
        "health" => Some(TOOL_PROVIDER_HEALTH),
        _ => None,
    }
}

/// Returns the [`PermissionScope`] required to invoke a direct asset-gen tool alias, or `None`
/// if unknown (or for [`TOOL_ASSET_GEN`], which depends on `args["op"]` — use
/// [`required_scope_for_call`]).
pub fn required_scope(tool_name: &str) -> Option<PermissionScope> {
    match tool_name {
        TOOL_GENERATE_IMAGE | TOOL_EDIT_IMAGE | TOOL_IMAGE_TO_3D | TOOL_REMOVE_BG
        | TOOL_CANCEL_JOB => Some(PermissionScope::SceneMutate),
        TOOL_JOB_STATUS | TOOL_PROVIDER_HEALTH => Some(PermissionScope::ReadOnly),
        _ => None,
    }
}

/// Returns the [`PermissionScope`] required to invoke `tool_name` with `args`, or `None` if the
/// tool name (or `op` for [`TOOL_ASSET_GEN`]) is unknown.
pub fn required_scope_for_call(tool_name: &str, args: &JsonValue) -> Option<PermissionScope> {
    if tool_name == TOOL_ASSET_GEN {
        let op = args.get("op").and_then(JsonValue::as_str)?;
        return op_tool_name(op).and_then(required_scope);
    }
    required_scope(tool_name)
}

/// Validates and strips the `op` discriminator from a [`TOOL_ASSET_GEN`] call, returning
/// `(canonical_alias_name, inner_args)`.
pub fn resolve_asset_gen_call(args: &JsonValue) -> Result<(&'static str, JsonValue), ToolError> {
    let map = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    let op_val = map
        .get("op")
        .ok_or_else(|| invalid("missing required string `op`"))?;
    let op = op_val
        .as_str()
        .ok_or_else(|| invalid("`op` must be a string"))?;
    if op.trim().is_empty() {
        return Err(invalid("`op` must not be blank"));
    }
    let alias = op_tool_name(op).ok_or_else(|| {
        invalid(format!(
            "unknown asset_gen op '{op}' (expected one of: {})",
            ASSET_GEN_OPS.join(", ")
        ))
    })?;
    let mut inner = map.clone();
    inner.remove("op");
    Ok((alias, JsonValue::Object(inner)))
}

fn ty(name: &str) -> JsonValue {
    json_obj(vec![("type", JsonValue::String(name.into()))])
}

fn schema(props: Vec<(&str, JsonValue)>, required: &[&str]) -> JsonValue {
    let mut fields = vec![
        ("type", JsonValue::String("object".into())),
        ("properties", json_obj(props)),
        ("additionalProperties", JsonValue::Bool(false)),
    ];
    if !required.is_empty() {
        fields.push((
            "required",
            JsonValue::Array(
                required
                    .iter()
                    .map(|r| JsonValue::String((*r).into()))
                    .collect(),
            ),
        ));
    }
    json_obj(fields)
}

/// `(name, description, inputSchema)` specification for the compact multiplexed `asset_gen` tool.
pub fn tool_spec() -> (&'static str, &'static str, JsonValue) {
    (
        TOOL_ASSET_GEN,
        "Asset gen.",
        schema(
            vec![
                (
                    "op",
                    json_obj(vec![
                        ("type", JsonValue::String("string".into())),
                        (
                            "enum",
                            JsonValue::Array(
                                ASSET_GEN_OPS
                                    .iter()
                                    .map(|op| JsonValue::String((*op).into()))
                                    .collect(),
                            ),
                        ),
                    ]),
                ),
                ("prompt", ty("string")),
                ("negative_prompt", ty("string")),
                ("width", ty("integer")),
                ("height", ty("integer")),
                ("seed", ty("integer")),
                ("steps", ty("integer")),
                ("guidance_scale", ty("number")),
                ("format", ty("string")),
                ("source_image_base64", ty("string")),
                ("source_path", ty("string")),
                ("mask_image_base64", ty("string")),
                (
                    "strength",
                    json_obj(vec![
                        ("type", JsonValue::String("number".into())),
                        ("minimum", JsonValue::Int(0)),
                        ("maximum", JsonValue::Int(1)),
                    ]),
                ),
                ("target_polycount", ty("integer")),
                ("mesh_format", ty("string")),
                ("generate_textures", ty("boolean")),
                ("alpha_matting", ty("boolean")),
                ("job_id", ty("string")),
                ("provider_id", ty("string")),
                ("save_rel_path", ty("string")),
            ],
            &["op"],
        ),
    )
}

/// `(name, description, inputSchema)` specifications advertised for asset generation in `tools/list`.
pub fn tool_specs() -> Vec<(&'static str, &'static str, JsonValue)> {
    vec![tool_spec()]
}

/// Dispatches an asset-generation MCP tool call against `registry`.
///
/// Accepts [`TOOL_ASSET_GEN`] (dispatching on `args["op"]`) as well as any of the seven direct
/// aliases in [`ASSET_GEN_TOOLS`]. `out_root` is required only when a request specifies
/// `save_rel_path` or `source_path`. Validation errors return [`ToolError::Rpc`] with
/// `INVALID_PARAMS` (`-32602`), missing `out_root` for filesystem parameters returns
/// [`ToolError::Rpc`] with `POLICY_DENIED` (`-32001`), and offline/provider/job failures return
/// [`ToolError::Tool`] with structured JSON (`isError: true`) so the MCP server never crashes.
pub fn dispatch(
    registry: &mut AssetGenRegistry,
    tool_name: &str,
    args: &JsonValue,
    out_root: Option<&Path>,
) -> Result<JsonValue, ToolError> {
    if tool_name == TOOL_ASSET_GEN {
        let (alias, inner) = resolve_asset_gen_call(args)?;
        return dispatch(registry, alias, &inner, out_root);
    }
    match tool_name {
        TOOL_GENERATE_IMAGE => handle_generate_image(registry, args, out_root),
        TOOL_EDIT_IMAGE => handle_edit_image(registry, args, out_root),
        TOOL_IMAGE_TO_3D => handle_image_to_3d(registry, args, out_root),
        TOOL_REMOVE_BG => handle_remove_bg(registry, args, out_root),
        TOOL_JOB_STATUS => handle_job_status(registry, args),
        TOOL_CANCEL_JOB => handle_cancel_job(registry, args),
        TOOL_PROVIDER_HEALTH => handle_provider_health(registry, args),
        other => Err(invalid(format!(
            "unknown asset-gen tool '{other}' (expected {TOOL_ASSET_GEN} or one of: {})",
            ASSET_GEN_TOOLS.join(", ")
        ))),
    }
}

fn invalid(msg: impl Into<String>) -> ToolError {
    ToolError::Rpc(INVALID_PARAMS, msg.into(), "invalid_params")
}

fn require_out_root(out_root: Option<&Path>) -> Result<&Path, ToolError> {
    out_root.ok_or_else(|| {
        ToolError::Rpc(
            POLICY_DENIED,
            "no export root granted (start with --out <dir>)".into(),
            "policy_denied",
        )
    })
}

fn error_hint(err: &AssetGenError) -> Option<&'static str> {
    match err.kind {
        AssetGenErrorKind::Offline => Some(
            "no asset-generation backend is online; configure/register a healthy AssetGenProvider \
             and call asset_gen (op: \"health\") to inspect registered backends",
        ),
        AssetGenErrorKind::ProviderNotFound => {
            Some("call asset_gen (op: \"health\") to list registered provider IDs")
        }
        AssetGenErrorKind::UnsupportedOperation => Some(
            "call asset_gen (op: \"health\") to check capabilities or pass another provider_id",
        ),
        AssetGenErrorKind::JobNotFound => {
            Some("verify the job_id returned by a previous asset generation call")
        }
        AssetGenErrorKind::Timeout | AssetGenErrorKind::Transport => {
            Some("backend request failed transiently; retry or inspect asset_gen (op: \"health\")")
        }
        AssetGenErrorKind::InvalidRequest
        | AssetGenErrorKind::Cancelled
        | AssetGenErrorKind::BackendFailure => None,
    }
}

fn provider_err(err: AssetGenError) -> ToolError {
    if err.kind == AssetGenErrorKind::InvalidRequest {
        return invalid(err.message);
    }
    let mut err_obj = err.to_json();
    if let (Some(hint), JsonValue::Object(map)) = (error_hint(&err), &mut err_obj) {
        map.insert("hint".into(), JsonValue::String(hint.into()));
    }
    ToolError::Tool(json_obj(vec![
        ("ok", JsonValue::Bool(false)),
        ("error", err_obj),
    ]))
}

fn fallback_policy_str(policy: FallbackPolicy) -> &'static str {
    match policy {
        FallbackPolicy::Strict => "strict",
        FallbackPolicy::FallbackToOffline => "fallback_to_offline",
        FallbackPolicy::FallbackToFirstHealthy => "fallback_to_first_healthy",
    }
}

struct Args<'a> {
    map: &'a BTreeMap<String, JsonValue>,
}

impl<'a> Args<'a> {
    fn new(v: &'a JsonValue, allowed: &[&str]) -> Result<Self, ToolError> {
        let map = v
            .as_object()
            .ok_or_else(|| invalid("arguments must be an object"))?;
        if let Some(k) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
            return Err(invalid(format!(
                "unknown argument `{k}` (allowed: {})",
                allowed.join(", ")
            )));
        }
        Ok(Self { map })
    }

    fn opt_str(&self, k: &str) -> Result<Option<&'a str>, ToolError> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_str()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a string"))),
        }
    }

    fn opt_non_blank_str(&self, k: &str) -> Result<Option<&'a str>, ToolError> {
        match self.opt_str(k)? {
            None => Ok(None),
            Some(s) if s.trim().is_empty() => Err(invalid(format!("`{k}` must not be blank"))),
            Some(s) => Ok(Some(s)),
        }
    }

    fn req_non_blank_str(&self, k: &str) -> Result<&'a str, ToolError> {
        self.opt_non_blank_str(k)?
            .ok_or_else(|| invalid(format!("missing required string `{k}`")))
    }

    fn opt_bool(&self, k: &str) -> Result<Option<bool>, ToolError> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_bool()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a boolean"))),
        }
    }

    fn opt_u64(&self, k: &str) -> Result<Option<u64>, ToolError> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a non-negative integer"))),
        }
    }

    fn opt_u32_nonzero(&self, k: &str) -> Result<Option<u32>, ToolError> {
        let Some(n) = self.opt_u64(k)? else {
            return Ok(None);
        };
        let n = u32::try_from(n).map_err(|_| invalid(format!("`{k}` overflows u32")))?;
        if n == 0 {
            return Err(invalid(format!("`{k}` must be greater than zero")));
        }
        Ok(Some(n))
    }

    fn opt_finite_f32(&self, k: &str) -> Result<Option<f32>, ToolError> {
        let Some(v) = self.map.get(k).filter(|v| !matches!(v, JsonValue::Null)) else {
            return Ok(None);
        };
        let raw = v
            .as_f64()
            .ok_or_else(|| invalid(format!("`{k}` must be a finite number")))?;
        if !raw.is_finite() {
            return Err(invalid(format!("`{k}` must be a finite number")));
        }
        let val = raw as f32;
        if !val.is_finite() {
            return Err(invalid(format!("`{k}` must be a finite f32")));
        }
        Ok(Some(val))
    }

    fn source_image(&self, out_root: Option<&Path>) -> Result<Vec<u8>, ToolError> {
        let b64 = self.opt_str("source_image_base64")?;
        let rel = self.opt_str("source_path")?;
        match (b64, rel) {
            (Some(_), Some(_)) => Err(invalid(
                "specify exactly one of `source_image_base64` or `source_path`, not both",
            )),
            (None, None) => Err(invalid(
                "must provide either `source_image_base64` or `source_path`",
            )),
            (Some(encoded), None) => decode_non_empty_base64(encoded, "source_image_base64"),
            (None, Some(path_str)) => {
                let root = require_out_root(out_root)?;
                let validated = validate_path_under_root(root, path_str, false, "source_path")?;
                read_source_image_bounded(&validated.abs_path)
            }
        }
    }

    fn save_target(&self, out_root: Option<&Path>) -> Result<Option<SaveTarget>, ToolError> {
        match self.opt_str("save_rel_path")? {
            None => Ok(None),
            Some(rel) => {
                let root = require_out_root(out_root)?;
                SaveTarget::capture(root, rel).map(Some)
            }
        }
    }
}

fn read_source_image_bounded(path: &Path) -> Result<Vec<u8>, ToolError> {
    let file =
        fs::File::open(path).map_err(|e| invalid(format!("cannot read `source_path`: {e}")))?;
    let len = file
        .metadata()
        .map_err(|e| invalid(format!("cannot inspect `source_path`: {e}")))?
        .len();
    if len > MAX_SOURCE_IMAGE_BYTES as u64 {
        return Err(invalid(format!(
            "`source_path` exceeds maximum size of {MAX_SOURCE_IMAGE_BYTES} bytes (got {len} bytes)"
        )));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(MAX_SOURCE_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| invalid(format!("cannot read `source_path`: {e}")))?;
    if bytes.len() > MAX_SOURCE_IMAGE_BYTES {
        return Err(invalid(format!(
            "`source_path` exceeds maximum size of {MAX_SOURCE_IMAGE_BYTES} bytes"
        )));
    }
    if bytes.is_empty() {
        return Err(invalid("`source_path` file must not be empty"));
    }
    Ok(bytes)
}

fn decode_non_empty_base64(encoded: &str, field: &str) -> Result<Vec<u8>, ToolError> {
    let bytes =
        base64_decode(encoded).map_err(|e| invalid(format!("invalid base64 in `{field}`: {e}")))?;
    if bytes.is_empty() {
        return Err(invalid(format!("`{field}` must not decode to empty bytes")));
    }
    Ok(bytes)
}

fn with_provider_override<F>(
    registry: &mut AssetGenRegistry,
    provider_id: Option<&str>,
    run: F,
) -> Result<AssetGenResponse, ToolError>
where
    F: FnOnce(&mut AssetGenRegistry) -> Result<AssetGenResponse, AssetGenError>,
{
    let Some(target) = provider_id else {
        return run(registry).map_err(provider_err);
    };
    let prev = registry.active_provider_id().map(str::to_owned);
    if let Err(err) = registry.set_active(target) {
        return Err(provider_err(err));
    }
    let result = run(registry);
    match prev {
        Some(prev_id) if prev_id != target => {
            let _ = registry.set_active(prev_id);
        }
        None => registry.clear_active(),
        Some(_) => {}
    }
    result.map_err(provider_err)
}

fn handle_generate_image(
    registry: &mut AssetGenRegistry,
    args: &JsonValue,
    out_root: Option<&Path>,
) -> Result<JsonValue, ToolError> {
    let a = Args::new(
        args,
        &[
            "prompt",
            "negative_prompt",
            "width",
            "height",
            "seed",
            "steps",
            "guidance_scale",
            "format",
            "provider_id",
            "save_rel_path",
        ],
    )?;
    let prompt = a.req_non_blank_str("prompt")?.to_owned();
    let negative_prompt = a.opt_str("negative_prompt")?.map(str::to_owned);
    let width = a.opt_u32_nonzero("width")?.unwrap_or(DEFAULT_IMAGE_WIDTH);
    let height = a.opt_u32_nonzero("height")?.unwrap_or(DEFAULT_IMAGE_HEIGHT);
    let seed = a.opt_u64("seed")?;
    let steps = a.opt_u32_nonzero("steps")?;
    let guidance_scale = a.opt_finite_f32("guidance_scale")?;
    if let Some(g) = guidance_scale
        && g < 0.0
    {
        return Err(invalid("`guidance_scale` must be non-negative"));
    }
    let format = a
        .opt_non_blank_str("format")?
        .unwrap_or(DEFAULT_IMAGE_FORMAT)
        .to_owned();
    let provider_id = a.opt_non_blank_str("provider_id")?.map(str::to_owned);
    let save_target = a.save_target(out_root)?;

    let req = GenerateImageRequest {
        prompt,
        negative_prompt,
        width,
        height,
        seed,
        steps,
        guidance_scale,
        format,
        extra: BTreeMap::new(),
    };
    let resp =
        with_provider_override(registry, provider_id.as_deref(), |r| r.generate_image(&req))?;
    format_generation_response(&resp, save_target)
}

fn handle_edit_image(
    registry: &mut AssetGenRegistry,
    args: &JsonValue,
    out_root: Option<&Path>,
) -> Result<JsonValue, ToolError> {
    let a = Args::new(
        args,
        &[
            "source_image_base64",
            "source_path",
            "mask_image_base64",
            "prompt",
            "strength",
            "seed",
            "steps",
            "format",
            "provider_id",
            "save_rel_path",
        ],
    )?;
    let source_image = a.source_image(out_root)?;
    let mask_image = match a.opt_str("mask_image_base64")? {
        None => None,
        Some(encoded) => Some(decode_non_empty_base64(encoded, "mask_image_base64")?),
    };
    let prompt = a.req_non_blank_str("prompt")?.to_owned();
    let strength = a.opt_finite_f32("strength")?.unwrap_or(DEFAULT_EDIT_STRENGTH);
    if !(0.0..=1.0).contains(&strength) {
        return Err(invalid("`strength` must be finite and within 0.0..=1.0"));
    }
    let seed = a.opt_u64("seed")?;
    let steps = a.opt_u32_nonzero("steps")?;
    let format = a
        .opt_non_blank_str("format")?
        .unwrap_or(DEFAULT_IMAGE_FORMAT)
        .to_owned();
    let provider_id = a.opt_non_blank_str("provider_id")?.map(str::to_owned);
    let save_target = a.save_target(out_root)?;

    let req = EditImageRequest {
        source_image,
        mask_image,
        prompt,
        strength,
        seed,
        steps,
        format,
        extra: BTreeMap::new(),
    };
    let resp = with_provider_override(registry, provider_id.as_deref(), |r| r.edit_image(&req))?;
    format_generation_response(&resp, save_target)
}

fn handle_image_to_3d(
    registry: &mut AssetGenRegistry,
    args: &JsonValue,
    out_root: Option<&Path>,
) -> Result<JsonValue, ToolError> {
    let a = Args::new(
        args,
        &[
            "source_image_base64",
            "source_path",
            "prompt",
            "target_polycount",
            "seed",
            "mesh_format",
            "generate_textures",
            "provider_id",
            "save_rel_path",
        ],
    )?;
    let source_image = a.source_image(out_root)?;
    let prompt = a.opt_str("prompt")?.map(str::to_owned);
    let target_polycount = a.opt_u32_nonzero("target_polycount")?;
    let seed = a.opt_u64("seed")?;
    let mesh_format = a
        .opt_non_blank_str("mesh_format")?
        .unwrap_or(DEFAULT_MESH_FORMAT)
        .to_owned();
    let generate_textures = a.opt_bool("generate_textures")?.unwrap_or(true);
    let provider_id = a.opt_non_blank_str("provider_id")?.map(str::to_owned);
    let save_target = a.save_target(out_root)?;

    let req = ImageTo3dRequest {
        source_image,
        prompt,
        target_polycount,
        seed,
        mesh_format,
        generate_textures,
        extra: BTreeMap::new(),
    };
    let resp = with_provider_override(registry, provider_id.as_deref(), |r| r.image_to_3d(&req))?;
    format_generation_response(&resp, save_target)
}

fn handle_remove_bg(
    registry: &mut AssetGenRegistry,
    args: &JsonValue,
    out_root: Option<&Path>,
) -> Result<JsonValue, ToolError> {
    let a = Args::new(
        args,
        &[
            "source_image_base64",
            "source_path",
            "alpha_matting",
            "format",
            "provider_id",
            "save_rel_path",
        ],
    )?;
    let source_image = a.source_image(out_root)?;
    let alpha_matting = a.opt_bool("alpha_matting")?.unwrap_or(false);
    let format = a
        .opt_non_blank_str("format")?
        .unwrap_or(DEFAULT_IMAGE_FORMAT)
        .to_owned();
    let provider_id = a.opt_non_blank_str("provider_id")?.map(str::to_owned);
    let save_target = a.save_target(out_root)?;

    let req = RemoveBgRequest {
        source_image,
        alpha_matting,
        format,
        extra: BTreeMap::new(),
    };
    let resp = with_provider_override(registry, provider_id.as_deref(), |r| r.remove_bg(&req))?;
    format_generation_response(&resp, save_target)
}

fn handle_job_status(registry: &AssetGenRegistry, args: &JsonValue) -> Result<JsonValue, ToolError> {
    let a = Args::new(args, &["job_id"])?;
    let job_id = AssetGenJobId::from(a.req_non_blank_str("job_id")?);
    let status = registry.job_status(&job_id).map_err(provider_err)?;
    Ok(format_job_status(&status))
}

fn handle_cancel_job(registry: &AssetGenRegistry, args: &JsonValue) -> Result<JsonValue, ToolError> {
    let a = Args::new(args, &["job_id"])?;
    let job_id = AssetGenJobId::from(a.req_non_blank_str("job_id")?);
    let status = registry.cancel_job(&job_id).map_err(provider_err)?;
    Ok(format_job_status(&status))
}

fn handle_provider_health(
    registry: &AssetGenRegistry,
    args: &JsonValue,
) -> Result<JsonValue, ToolError> {
    let a = Args::new(args, &["provider_id"])?;
    let requested = a.opt_non_blank_str("provider_id")?;
    let active = registry.active_provider_id();
    let selected_health = registry.health_check(requested);
    let health_list = match requested {
        Some(_) => vec![selected_health.to_json()],
        None => registry
            .probe_all_health()
            .into_iter()
            .map(|h| h.to_json())
            .collect(),
    };
    let providers = registry
        .list_providers()
        .into_iter()
        .map(|p| p.to_json())
        .collect();
    let reported_id = requested
        .or(active)
        .map_or(JsonValue::Null, |id| JsonValue::String(id.to_owned()));
    Ok(json_obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("provider_id", reported_id),
        (
            "active_provider_id",
            active.map_or(JsonValue::Null, |id| JsonValue::String(id.to_owned())),
        ),
        (
            "fallback_policy",
            JsonValue::String(fallback_policy_str(registry.fallback_policy()).into()),
        ),
        ("providers", JsonValue::Array(providers)),
        ("health", JsonValue::Array(health_list)),
        ("selected_health", selected_health.to_json()),
    ]))
}

fn format_job_status(status: &AssetGenJobStatus) -> JsonValue {
    let mut map = match status.to_json() {
        JsonValue::Object(m) => m,
        _ => BTreeMap::new(),
    };
    map.insert("ok".into(), JsonValue::Bool(true));
    JsonValue::Object(map)
}

fn format_generation_response(
    resp: &AssetGenResponse,
    save_target: Option<SaveTarget>,
) -> Result<JsonValue, ToolError> {
    let mut artifact_values = Vec::with_capacity(resp.artifacts.len());
    let mut saved_paths = Vec::new();
    let mut warnings: Vec<_> = resp
        .warnings
        .iter()
        .cloned()
        .map(JsonValue::String)
        .collect();

    if let Some(target) = save_target
        && !resp.artifacts.is_empty()
    {
        let set = GeneratedSet::prepare(target, &resp.artifacts)?;
        for (artifact, member) in resp.artifacts.iter().zip(&set.members) {
            let path = member.dest.abs_path.display().to_string();
            artifact_values.push(artifact_json(
                artifact,
                Some((&path, &member.dest.rel_path)),
            ));
            saved_paths.push(JsonValue::String(path));
        }
        warnings.extend(set.publish()?.into_iter().map(JsonValue::String));
    } else {
        for artifact in &resp.artifacts {
            artifact_values.push(artifact_json(artifact, None));
        }
    }

    let seed_used = resp
        .seed_used
        .and_then(|s| i64::try_from(s).ok())
        .map_or_else(
            || {
                resp.seed_used
                    .map_or(JsonValue::Null, |s| JsonValue::String(s.to_string()))
            },
            JsonValue::Int,
        );
    Ok(json_obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("provider_id", JsonValue::String(resp.provider_id.clone())),
        ("job_id", JsonValue::String(resp.job_id.0.clone())),
        (
            "operation",
            JsonValue::String(resp.operation.as_str().to_owned()),
        ),
        ("state", JsonValue::String(resp.state.as_str().to_owned())),
        ("artifacts", JsonValue::Array(artifact_values)),
        ("saved_paths", JsonValue::Array(saved_paths)),
        ("seed_used", seed_used),
        ("warnings", JsonValue::Array(warnings)),
    ]))
}

fn artifact_json(artifact: &AssetGenArtifact, saved: Option<(&str, &str)>) -> JsonValue {
    let mut map = match artifact.to_json() {
        JsonValue::Object(m) => m,
        _ => BTreeMap::new(),
    };
    if let Some((abs_path, rel_path)) = saved {
        map.insert("saved_path".into(), JsonValue::String(abs_path.to_owned()));
        map.insert(
            "saved_rel_path".into(),
            JsonValue::String(rel_path.to_owned()),
        );
    }
    JsonValue::Object(map)
}

fn derive_artifact_rel_path(base_rel: &str, artifact: &AssetGenArtifact, idx: usize) -> String {
    let base = Path::new(base_rel);
    let parent = base.parent().filter(|p| !p.as_os_str().is_empty());
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("artifact");
    let ext = Path::new(&artifact.filename)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .or_else(|| base.extension().and_then(|e| e.to_str()))
        .unwrap_or("bin");
    let file_name = format!("{stem}_{idx}.{ext}");
    match parent {
        Some(dir) => format!("{}/{file_name}", dir.to_string_lossy()),
        None => file_name,
    }
}

#[derive(Debug, Clone)]
struct ValidatedPath {
    canon_root: PathBuf,
    rel_components: Vec<String>,
    rel_path: String,
    abs_path: PathBuf,
}

fn validate_path_under_root(
    out_root: &Path,
    raw_rel: &str,
    for_write: bool,
    field: &str,
) -> Result<ValidatedPath, ToolError> {
    if raw_rel.trim().is_empty() {
        return Err(invalid(format!("`{field}` must not be blank")));
    }
    if raw_rel.contains('\0') {
        return Err(invalid(format!("`{field}` must not contain NUL bytes")));
    }
    if raw_rel.contains('\\') {
        return Err(invalid(format!(
            "`{field}` must use forward slashes and must not contain backslashes"
        )));
    }
    if raw_rel.starts_with('/') || raw_rel.ends_with('/') {
        return Err(invalid(format!(
            "`{field}` must be a relative file path under --out"
        )));
    }

    let rel = Path::new(raw_rel);
    if rel.is_absolute() {
        return Err(invalid(format!(
            "`{field}` must be a relative path under --out"
        )));
    }

    let mut rel_components = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| invalid(format!("`{field}` must be valid UTF-8")))?;
                rel_components.push(s.to_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "`{field}` must not escape --out (rejected component in `{raw_rel}`)"
                )));
            }
        }
    }
    if rel_components.is_empty() {
        return Err(invalid(format!(
            "`{field}` must name a file under --out"
        )));
    }

    let root_meta = fs::symlink_metadata(out_root)
        .map_err(|e| invalid(format!("export root {} is unusable: {e}", out_root.display())))?;
    if root_meta.file_type().is_symlink() {
        return Err(invalid(format!(
            "export root {} must not be a symlink",
            out_root.display()
        )));
    }
    if !root_meta.is_dir() {
        return Err(invalid(format!(
            "export root {} is not a directory",
            out_root.display()
        )));
    }
    let canon_root = foundation::path::canonicalize(out_root)
        .map_err(|e| invalid(format!("export root {} is unusable: {e}", out_root.display())))?;
    if !canon_root.is_dir() {
        return Err(invalid(format!(
            "export root {} is not a directory",
            out_root.display()
        )));
    }

    let mut cur = canon_root.clone();
    let last_idx = rel_components.len() - 1;
    for (idx, seg) in rel_components.iter().enumerate() {
        cur.push(seg);
        let is_last = idx == last_idx;
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(invalid(format!(
                        "`{field}` must not traverse or target symlinks"
                    )));
                }
                if !is_last && !meta.is_dir() {
                    return Err(invalid(format!(
                        "`{field}` parent component `{seg}` is not a directory"
                    )));
                }
                if is_last && for_write && meta.is_dir() {
                    return Err(invalid(format!(
                        "`{field}` destination `{raw_rel}` is a directory"
                    )));
                }
                if is_last && !meta.is_file() {
                    return Err(invalid(format!(
                        "`{field}` `{raw_rel}` is not a regular file"
                    )));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !for_write {
                    return Err(invalid(format!("`{field}` `{raw_rel}` does not exist")));
                }
                break;
            }
            Err(e) => {
                return Err(invalid(format!(
                    "`{field}` `{raw_rel}` cannot be inspected: {e}"
                )));
            }
        }
    }

    let mut abs_path = canon_root.clone();
    for seg in &rel_components {
        abs_path.push(seg);
    }
    if !for_write {
        let canon_file = foundation::path::canonicalize(&abs_path)
            .map_err(|e| invalid(format!("`{field}` `{raw_rel}` is unusable: {e}")))?;
        if !canon_file.starts_with(&canon_root) {
            return Err(invalid(format!("`{field}` escapes --out")));
        }
    }

    let rel_path = rel_components.join("/");
    Ok(ValidatedPath {
        canon_root,
        rel_components,
        rel_path,
        abs_path,
    })
}

fn write_error_json(msg: String) -> JsonValue {
    json_obj(vec![
        ("ok", JsonValue::Bool(false)),
        (
            "error",
            json_obj(vec![
                ("kind", JsonValue::String("io_error".into())),
                ("code", JsonValue::String("write_failed".into())),
                ("message", JsonValue::String(msg)),
                ("retryable", JsonValue::Bool(false)),
            ]),
        ),
    ])
}

fn write_failed(message: impl Into<String>) -> ToolError {
    ToolError::Tool(write_error_json(message.into()))
}

fn at(path: &Path, err: impl std::fmt::Display) -> String {
    format!("{}: {err}", path.display())
}

/// A dangling link still occupies its name.
fn entry(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(at(path, e)),
    }
}

fn vacant(path: &Path) -> Result<(), String> {
    if entry(path)?.is_some() {
        return Err(at(path, "destination occupied"));
    }
    Ok(())
}

/// Retain the identity of each ancestor. A parent can be replaced by a
/// different ordinary directory as well as by a symlink during generation.
struct Directory {
    path: PathBuf,
    id: foundation::file_id::FileId,
    #[cfg(unix)]
    _handle: Option<fs::File>,
}

impl Directory {
    fn capture(path: PathBuf) -> Result<Self, String> {
        let metadata = fs::symlink_metadata(&path).map_err(|e| at(&path, e))?;
        if !metadata.is_dir() {
            return Err(at(&path, "expected a directory"));
        }
        let id = foundation::file_id::FileId::from_path(&path).map_err(|e| at(&path, e))?;
        Ok(Self {
            #[cfg(unix)]
            // Pin the inode against reuse where directory read access permits.
            _handle: fs::File::open(&path).ok(),
            path,
            id,
        })
    }

    fn check(&self) -> Result<(), String> {
        let current = fs::symlink_metadata(&self.path).map_err(|e| at(&self.path, e))?;
        let current_id =
            foundation::file_id::FileId::from_path(&self.path).map_err(|e| at(&self.path, e))?;
        if !current.is_dir() || self.id != current_id {
            return Err(at(&self.path, "directory changed"));
        }
        Ok(())
    }
}

/// Check the directory entry against the open file as well as its content.
/// Keeping the handle through each rename also covers reused creation times
/// at Windows destination names. No old user files are buffered in memory.
struct SavedFile {
    path: PathBuf,
    handle: fs::File,
    digest: String,
    permissions: fs::Permissions,
}

impl SavedFile {
    fn original(path: &Path) -> Result<Option<Self>, String> {
        let Some(metadata) = entry(path)? else {
            return Ok(None);
        };
        if !metadata.is_file() || metadata.permissions().readonly() {
            return Err(at(path, "not a writable regular file"));
        }
        let named_id = foundation::file_id::FileId::from_path(path).map_err(|e| at(path, e))?;
        let mut handle = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| at(path, e))?;
        let opened_id = foundation::file_id::FileId::from_file(&handle).map_err(|e| at(path, e))?;
        if opened_id != named_id {
            return Err(at(path, "file changed while opening"));
        }
        let (_, digest) =
            foundation::sha256::sha256_reader(&mut handle).map_err(|e| at(path, e))?;
        Ok(Some(Self {
            path: path.to_owned(),
            handle,
            digest,
            permissions: metadata.permissions(),
        }))
    }

    fn stage(
        path: PathBuf,
        artifact: &AssetGenArtifact,
        prior: Option<&Self>,
    ) -> Result<Self, String> {
        let mut handle = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| at(&path, e))?;
        let mut write = || -> io::Result<fs::Permissions> {
            handle.write_all(&artifact.bytes)?;
            #[cfg(unix)]
            if let Some(old) = prior {
                use std::os::unix::fs::PermissionsExt;
                handle
                    .set_permissions(fs::Permissions::from_mode(old.permissions.mode() & 0o777))?;
            }
            #[cfg(not(unix))]
            let _ = prior;
            handle.sync_all()?;
            Ok(handle.metadata()?.permissions())
        };
        let permissions = match write() {
            Ok(permissions) => permissions,
            Err(error) => {
                // Even a short write only owns its own prefix. Refuse to
                // delete another writer's content at this stage name.
                let cleanup = || -> Result<(), String> {
                    let meta = handle.metadata().map_err(|e| at(&path, e))?;
                    let len = usize::try_from(meta.len()).map_err(|e| at(&path, e))?;
                    let bytes = artifact
                        .bytes
                        .get(..len)
                        .ok_or_else(|| at(&path, "longer than staged payload"))?;
                    Self {
                        path: path.clone(),
                        handle,
                        digest: foundation::sha256::sha256_hex(bytes),
                        permissions: meta.permissions(),
                    }
                    .remove()
                };
                let mut problem = at(&path, error);
                if let Err(detail) = cleanup() {
                    problem.push_str(&format!("; cleanup failed: {detail}"));
                }
                return Err(problem);
            }
        };
        Ok(Self {
            path,
            handle,
            digest: artifact.sha256_hex.clone(),
            permissions,
        })
    }

    fn check(&self) -> Result<(), String> {
        let path = &self.path;
        let named = fs::symlink_metadata(path).map_err(|e| at(path, e))?;
        let named_id = foundation::file_id::FileId::from_path(path).map_err(|e| at(path, e))?;
        let opened = self.handle.metadata().map_err(|e| at(path, e))?;
        let opened_id =
            foundation::file_id::FileId::from_file(&self.handle).map_err(|e| at(path, e))?;
        if !named.is_file()
            || opened_id != named_id
            || named.permissions() != self.permissions
            || named.len() != opened.len()
        {
            return Err(at(path, "file or permissions changed"));
        }
        #[cfg(unix)]
        let mut file = {
            use std::io::Seek;
            let mut handle = &self.handle;
            handle.rewind().map_err(|e| at(path, e))?;
            handle
        };
        // Keep the named-path digest check as defense in depth on non-Unix.
        #[cfg(not(unix))]
        let mut file = fs::File::open(path).map_err(|e| at(path, e))?;
        let (_, digest) = foundation::sha256::sha256_reader(&mut file).map_err(|e| at(path, e))?;
        if !digest.eq_ignore_ascii_case(&self.digest) {
            return Err(at(path, "file contents changed"));
        }
        let current = fs::symlink_metadata(path).map_err(|e| at(path, e))?;
        let current_id = foundation::file_id::FileId::from_path(path).map_err(|e| at(path, e))?;
        if !current.is_file()
            || opened_id != current_id
            || current.permissions() != self.permissions
            || current.len() != opened.len()
        {
            return Err(at(path, "file changed during verification"));
        }
        Ok(())
    }

    fn move_to(&mut self, to: &Path) -> Result<(), String> {
        self.check()?;
        vacant(to)?;
        fs::rename(&self.path, to).map_err(|e| at(to, e))?;
        self.path = to.to_owned();
        Ok(())
    }

    fn remove(self) -> Result<(), String> {
        self.check()?;
        fs::remove_file(&self.path).map_err(|e| at(&self.path, e))
    }
}

/// The base destination and all existing parents are known before calling
/// the provider. The sibling extensions are known only after it returns.
struct SaveTarget {
    base: ValidatedPath,
    parents: Vec<Directory>,
    prior: Option<SavedFile>,
}

impl SaveTarget {
    fn capture(root: &Path, rel: &str) -> Result<Self, ToolError> {
        let base = validate_path_under_root(root, rel, true, "save_rel_path")?;
        let mut path = base.canon_root.clone();
        let mut parents = vec![Directory::capture(path.clone()).map_err(write_failed)?];
        for name in &base.rel_components[..base.rel_components.len() - 1] {
            path.push(name);
            if entry(&path).map_err(write_failed)?.is_none() {
                break;
            }
            parents.push(Directory::capture(path.clone()).map_err(write_failed)?);
        }
        let prior = SavedFile::original(&base.abs_path).map_err(write_failed)?;
        Ok(Self {
            base,
            parents,
            prior,
        })
    }
}

struct Member {
    dest: ValidatedPath,
    prior: Option<SavedFile>,
    next: Option<SavedFile>,
}

impl Member {
    fn check_destination(&self) -> Result<(), String> {
        match &self.prior {
            Some(old) => old.check(),
            None => vacant(&self.dest.abs_path),
        }
    }

    fn backup(&self) -> Option<&SavedFile> {
        self.prior
            .as_ref()
            .filter(|old| old.path != self.dest.abs_path)
    }

    fn finish(&mut self, committed: bool, issues: &mut Vec<String>) {
        if committed {
            if self.backup().is_some()
                && let Some(old) = self.prior.take()
                && let Err(problem) = old.remove()
            {
                issues.push(problem);
            }
            return;
        }

        // Keep a valid installed copy if the backup itself was tampered with.
        if let Some(old) = self.backup()
            && let Err(problem) = old.check()
        {
            issues.push(format!("cannot verify recovery backup {problem}"));
            if self
                .next
                .as_ref()
                .is_some_and(|new| new.path == self.dest.abs_path)
            {
                return;
            }
        }
        // Release the handle before restoring this name on Windows.
        if let Some(next) = self.next.take()
            && let Err(problem) = next.remove()
        {
            issues.push(problem);
        }
        if let Some(old) = &mut self.prior
            && old.path != self.dest.abs_path
            && let Err(problem) = old.move_to(&self.dest.abs_path)
        {
            issues.push(format!(
                "failed to restore {problem}; recovery backup: {}",
                old.path.display()
            ));
        }
    }
}

/// Every derived file is a sibling. Keep the staged files and replacement
/// backups in a single exclusively created directory on the same filesystem.
/// This recovers from reported failures and unwinding. Readers can observe
/// intermediate moves, and a concurrent writer can race a path check and
/// rename. This is not a crash-atomic filesystem transaction.
struct GeneratedSet {
    parents: Vec<Directory>,
    existing: usize,
    stage: Option<Directory>,
    members: Vec<Member>,
    installed: usize,
    finished: bool,
}

impl GeneratedSet {
    fn prepare(mut target: SaveTarget, artifacts: &[AssetGenArtifact]) -> Result<Self, ToolError> {
        let base = target.base;
        let mut set = Self {
            existing: target.parents.len(),
            parents: target.parents,
            stage: None,
            members: Vec::with_capacity(artifacts.len()),
            installed: 0,
            finished: false,
        };
        set.check_dirs().map_err(write_failed)?;
        let parent = set.parents.last().expect("validated root");
        if set.existing < base.rel_components.len() {
            vacant(&parent.path.join(&base.rel_components[set.existing - 1]))
                .map_err(write_failed)?;
        }
        let mut names = BTreeSet::new();
        for (i, artifact) in artifacts.iter().enumerate() {
            let (dest, prior) = if i == 0 {
                (base.clone(), target.prior.take())
            } else {
                let rel = derive_artifact_rel_path(&base.rel_path, artifact, i);
                let dest = validate_path_under_root(&base.canon_root, &rel, true, "save_rel_path")?;
                if dest.abs_path.parent() != base.abs_path.parent() {
                    return Err(invalid("derived output changed parent directory"));
                }
                let prior = SavedFile::original(&dest.abs_path).map_err(write_failed)?;
                (dest, prior)
            };
            if !names.insert(dest.rel_path.to_ascii_lowercase()) {
                return Err(invalid(format!("duplicate output {}", dest.rel_path)));
            }
            if !foundation::sha256::sha256_hex(&artifact.bytes)
                .eq_ignore_ascii_case(&artifact.sha256_hex)
            {
                return Err(write_failed(at(&dest.abs_path, "payload SHA-256 mismatch")));
            }
            let member = Member {
                dest,
                prior,
                next: None,
            };
            member.check_destination().map_err(write_failed)?;
            set.members.push(member);
        }
        if let Err(cause) = set.stage_all(&base, artifacts) {
            return Err(set.abort(cause));
        }
        Ok(set)
    }

    fn check_dirs(&self) -> Result<(), String> {
        for dir in self.parents.iter().chain(self.stage.iter()) {
            dir.check()?;
        }
        Ok(())
    }

    fn stage_all(
        &mut self,
        base: &ValidatedPath,
        artifacts: &[AssetGenArtifact],
    ) -> Result<(), String> {
        self.check_dirs()?;
        for name in &base.rel_components[self.existing - 1..base.rel_components.len() - 1] {
            let path = self.parents.last().expect("validated root").path.join(name);
            fs::create_dir(&path).map_err(|e| at(&path, e))?;
            self.parents.push(Directory::capture(path)?);
        }
        let parent = &self.parents.last().expect("validated root").path;
        let folder = loop {
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!(".forge-model-set.{}.{seq}", std::process::id());
            if self.members.iter().any(|m| {
                m.dest
                    .rel_components
                    .last()
                    .is_some_and(|leaf| leaf.eq_ignore_ascii_case(&name))
            }) {
                continue;
            }
            let path = parent.join(name);
            #[cfg(unix)]
            let created = {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(&path)
            };
            #[cfg(not(unix))]
            let created = fs::create_dir(&path);
            match created {
                Ok(()) => break Directory::capture(path)?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(at(&path, e)),
            }
        };
        let stage = folder.path.clone();
        self.stage = Some(folder);
        for (i, artifact) in artifacts.iter().enumerate() {
            self.check_dirs()?;
            let member = &mut self.members[i];
            let path = stage.join(format!("{i}.new"));
            member.next = Some(
                SavedFile::stage(path, artifact, member.prior.as_ref())
                    .map_err(|error| at(&member.dest.abs_path, error))?,
            );
        }
        Ok(())
    }

    fn install_next(&mut self) -> Result<(), String> {
        self.check_dirs()?;
        let index = self.installed;
        if index == 0 {
            // All payloads must be complete before the first original moves.
            for member in &self.members {
                member.check_destination()?;
                member.next.as_ref().expect("staged member").check()?;
            }
        }
        let member = &mut self.members[index];
        if let Some(previous) = &mut member.prior {
            let folder = &self.stage.as_ref().expect("staged set").path;
            previous.move_to(&folder.join(format!("{index}.old")))?;
        }
        self.check_dirs()?;
        let member = &mut self.members[index];
        member
            .next
            .as_mut()
            .expect("staged member")
            .move_to(&member.dest.abs_path)?;
        self.installed += 1;
        Ok(())
    }

    fn publish(mut self) -> Result<Vec<String>, ToolError> {
        while self.installed < self.members.len() {
            if let Err(cause) = self.install_next() {
                return Err(self.abort(cause));
            }
        }
        // Never discard a backup if a previously installed member no longer matches.
        let check = self.check_dirs().and_then(|()| {
            self.members
                .iter()
                .try_for_each(|member| member.next.as_ref().expect("installed member").check())
        });
        if let Err(cause) = check {
            return Err(self.abort(cause));
        }
        Ok(self.finish(true))
    }

    fn abort(&mut self, mut cause: String) -> ToolError {
        for detail in self.finish(false) {
            cause.push_str("; ");
            cause.push_str(&detail);
        }
        let mut error = write_error_json(cause);
        if self.stage.is_some() && self.check_dirs().is_ok() {
            let paths: Vec<_> = self
                .members
                .iter()
                .filter_map(Member::backup)
                .filter(|file| file.check().is_ok())
                .map(|file| JsonValue::String(file.path.display().to_string()))
                .collect();
            if !paths.is_empty()
                && let JsonValue::Object(body) = &mut error
                && let Some(JsonValue::Object(detail)) = body.get_mut("error")
            {
                detail.insert("recovery_paths".into(), JsonValue::Array(paths));
            }
        }
        ToolError::Tool(error)
    }

    /// A failed cleanup after commit is a warning. A failed restore before
    /// commit must identify the recovery file and leave it in place.
    fn finish(&mut self, committed: bool) -> Vec<String> {
        let mut issues = Vec::new();
        if self.finished {
            return issues;
        }
        self.finished = true;
        if self.stage.is_some() {
            for i in (0..self.members.len()).rev() {
                if let Err(problem) = self.check_dirs() {
                    issues.push(problem);
                    for backup in self.members.iter().filter_map(Member::backup) {
                        issues.push(at(&backup.path, "recovery location changed, check backup"));
                    }
                    return issues;
                }
                self.members[i].finish(committed, &mut issues);
            }
        }
        if self.members.iter().any(|m| m.backup().is_some()) {
            return issues;
        }
        // Remove only owned, empty directories. Never recursively clean a
        // name that may now contain someone else's files or a recovery copy.
        if let Some(stage) = &self.stage
            && let Err(problem) = self
                .check_dirs()
                .and_then(|()| fs::remove_dir(&stage.path).map_err(|e| at(&stage.path, e)))
        {
            issues.push(problem);
        }
        if !committed {
            self.stage = None;
            while self.parents.len() > self.existing {
                if let Err(problem) = self.check_dirs() {
                    issues.push(problem);
                    break;
                }
                let parent = self.parents.pop().expect("created parent");
                if let Err(e) = fs::remove_dir(&parent.path) {
                    issues.push(at(&parent.path, e));
                    break;
                }
            }
        }
        issues
    }
}

impl Drop for GeneratedSet {
    fn drop(&mut self) {
        let _ = self.finish(false);
    }
}

#[cfg(test)]
mod generated_set {
    use super::*;
    use foundation::path::Canonical as _;
    use agent_api::asset_gen::AssetGenArtifactKind;

    struct Site(PathBuf);

    impl Site {
        fn new() -> Self {
            let base = foundation::native::resolve_scratch_dir(Some(Path::new(env!(
                "CARGO_MANIFEST_DIR"
            ))));
            fs::create_dir_all(&base).unwrap();
            let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = base.join(format!("model-set-test-{}-{id}", std::process::id()));
            fs::create_dir(&root).unwrap();
            Self(root.canonical().unwrap())
        }

        fn stage(&self, name: &str) -> GeneratedSet {
            let target = SaveTarget::capture(&self.0, name).unwrap();
            let artifacts: Vec<_> = (0..3)
                .map(|i| {
                    AssetGenArtifact::new(
                        format!("record-{i}"),
                        AssetGenArtifactKind::MetadataJson,
                        "application/json",
                        "details.json",
                        payload(i),
                        None,
                        None,
                        BTreeMap::new(),
                    )
                })
                .collect();
            GeneratedSet::prepare(target, &artifacts).unwrap()
        }

        fn retry(&self) {
            let warnings = self.stage("a.json").publish().unwrap();
            assert!(warnings.is_empty(), "{warnings:?}");
            for (i, path) in ["a.json", "a_1.json", "a_2.json"].iter().enumerate() {
                assert_eq!(fs::read(self.0.join(path)).unwrap(), payload(i));
            }
        }
    }

    impl Drop for Site {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn payload(i: usize) -> Vec<u8> {
        format!(r#"{{"member":{i}}}"#).into_bytes()
    }

    fn write_error(set: GeneratedSet) -> JsonValue {
        let ToolError::Tool(response) = set.publish().unwrap_err() else {
            panic!("expected a structured write failure");
        };
        assert_eq!(response.get("ok"), Some(&JsonValue::Bool(false)));
        assert!(response.get("saved_paths").is_none());
        let detail = response.get("error").unwrap();
        assert_eq!(detail.get("code").unwrap().as_str(), Some("write_failed"));
        assert_eq!(detail.get("retryable").unwrap().as_bool(), Some(false));
        detail.clone()
    }

    #[test]
    fn failed_last_move_rolls_back_old_and_new_members_and_allows_retry() {
        let site = Site::new();
        let root = &site.0;
        fs::write(root.join("a.json"), "first old").unwrap();
        fs::write(root.join("a_2.json"), "last old").unwrap();
        let mut set = site.stage("a.json");
        set.install_next().unwrap();
        set.install_next().unwrap();
        assert_eq!(fs::read(root.join("a.json")).unwrap(), payload(0));
        assert_eq!(fs::read(root.join("a_1.json")).unwrap(), payload(1));
        // The last move will fail after its original has gone to backup.
        let last = &set.members[2].next.as_ref().unwrap().path;
        let moved = root.join("moved");
        fs::rename(last, &moved).unwrap();
        let detail = write_error(set);
        assert!(detail.get("recovery_paths").is_none());
        assert_eq!(fs::read(root.join("a.json")).unwrap(), b"first old");
        assert!(!root.join("a_1.json").exists());
        assert_eq!(fs::read(root.join("a_2.json")).unwrap(), b"last old");
        assert_eq!(fs::read(&moved).unwrap(), payload(2));
        assert_eq!(fs::read_dir(root).unwrap().count(), 3);
        site.retry();
    }

    #[test]
    fn blocked_restore_discloses_the_original_and_preserves_the_late_occupants() {
        let site = Site::new();
        let root = &site.0;
        let first = root.join("a.json");
        let late = root.join("a_2.json");
        fs::write(&first, "only original").unwrap();
        let mut set = site.stage("a.json");
        set.install_next().unwrap();
        set.install_next().unwrap();
        let backup = set.members[0].backup().unwrap().path.clone();
        // A same-size edit to the installed file must not be deleted. A
        // separate writer wins the last name before publication reaches it.
        fs::write(&first, payload(7)).unwrap();
        fs::create_dir(&late).unwrap();
        fs::write(late.join("notes"), b"late").unwrap();
        let detail = write_error(set);
        let msg = detail.get("message").unwrap().as_str().unwrap();
        assert!(
            msg.contains("a_2.json") && msg.contains("failed to restore"),
            "{msg}"
        );
        assert!(msg.contains(&backup.display().to_string()), "{msg}");
        let paths = detail.get("recovery_paths").unwrap().as_array().unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(Path::new(paths[0].as_str().unwrap()), backup);
        assert_eq!(fs::read(&backup).unwrap(), b"only original");
        assert_eq!(fs::read(&first).unwrap(), payload(7));
        assert!(!root.join("a_1.json").exists());
        assert_eq!(fs::read(late.join("notes")).unwrap(), b"late");
        assert_eq!(fs::read_dir(backup.parent().unwrap()).unwrap().count(), 1);
        // Resolve the conflict externally and retry with the retained copy.
        fs::rename(&first, root.join("edited")).unwrap();
        fs::rename(&late, root.join("independent")).unwrap();
        fs::rename(&backup, &first).unwrap();
        fs::remove_dir(backup.parent().unwrap()).unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"only original");
        site.retry();
        assert_eq!(fs::read(root.join("edited")).unwrap(), payload(7));
    }

    #[test]
    fn changed_last_original_and_replaced_stage_are_detected_before_the_first_move() {
        for replace_stage in [false, true] {
            let site = Site::new();
            let root = &site.0;
            let first = root.join("a.json");
            let last = root.join("a_2.json");
            fs::write(&first, "original").unwrap();
            fs::write(&last, "last").unwrap();
            let set = site.stage("a.json");
            let staged = set.members[2].next.as_ref().unwrap().path.clone();
            if replace_stage {
                fs::rename(&staged, root.join("original-stage")).unwrap();
                fs::write(&staged, payload(9)).unwrap();
                #[cfg(windows)]
                {
                    use std::os::windows::fs::FileTimesExt;
                    let created = fs::metadata(root.join("original-stage"))
                        .unwrap()
                        .created()
                        .unwrap();
                    OpenOptions::new()
                        .write(true)
                        .open(&staged)
                        .unwrap()
                        .set_times(fs::FileTimes::new().set_created(created))
                        .unwrap();
                }
            } else {
                fs::write(&last, "edit").unwrap();
            }
            let error = write_error(set);
            assert!(error.get("recovery_paths").is_none());
            assert_eq!(fs::read(first).unwrap(), b"original");
            assert!(!root.join("a_1.json").exists());
            if replace_stage {
                assert_eq!(fs::read(&staged).unwrap(), payload(9));
                assert_eq!(fs::read(root.join("original-stage")).unwrap(), payload(2));
                assert_eq!(fs::read(last).unwrap(), b"last");
            } else {
                assert_eq!(fs::read(last).unwrap(), b"edit");
                assert_eq!(fs::read_dir(root).unwrap().count(), 2);
            }
        }
    }

    #[test]
    fn unwinding_restores_originals_and_removes_only_new_empty_parents() {
        let site = Site::new();
        let keep = site.0.join("keep");
        fs::create_dir(&keep).unwrap();
        fs::write(keep.join("a.json"), b"original").unwrap();
        for name in ["keep/a.json", "keep/new/sub/a.json"] {
            let mut set = site.stage(name);
            set.install_next().unwrap();
            set.install_next().unwrap();
            assert_eq!(fs::read(site.0.join(name)).unwrap(), payload(0));
            let result = std::panic::catch_unwind(move || {
                let _interrupted = set;
                panic!("interrupted publication");
            });
            assert!(result.is_err());
            assert_eq!(fs::read(keep.join("a.json")).unwrap(), b"original");
            assert_eq!(fs::read_dir(&keep).unwrap().count(), 1);
        }
    }

    #[test]
    fn committed_cleanup_warning_preserves_a_foreign_stage_member() {
        let site = Site::new();
        let set = site.stage("a.json");
        let foreign = set.stage.as_ref().unwrap().path.join("other");
        fs::write(&foreign, "another writer").unwrap();
        let warnings = set.publish().unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains(&foreign.parent().unwrap().display().to_string()))
        );
        assert_eq!(fs::read(foreign).unwrap(), b"another writer");
        assert_eq!(fs::read(site.0.join("a_2.json")).unwrap(), payload(2));
    }
}

/// Encodes `bytes` as standard RFC 4648 base64 with `=` padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_b64_char(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(format!("invalid base64 character 0x{b:02X}")),
    }
}

/// Strictly decodes standard RFC 4648 base64 (`A-Za-z0-9+/` with `=` padding).
///
/// Rejects whitespace, non-alphabet characters, lengths not divisible by 4,
/// misplaced padding, and non-zero trailing pad bits.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let raw = input.as_bytes();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    if !raw.len().is_multiple_of(4) {
        return Err(format!(
            "base64 length {} is not a multiple of 4",
            raw.len()
        ));
    }
    let chunk_count = raw.len() / 4;
    let mut out = Vec::with_capacity(chunk_count * 3);
    for (idx, chunk) in raw.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == chunk_count;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';

        if chunk[0] == b'=' || chunk[1] == b'=' {
            return Err("invalid base64 padding".into());
        }
        if (pad2 || pad3) && !is_last {
            return Err("padding '=' is only valid in the final base64 quantum".into());
        }
        if pad2 && !pad3 {
            return Err("invalid base64 padding".into());
        }

        let v0 = decode_b64_char(chunk[0])?;
        let v1 = decode_b64_char(chunk[1])?;
        if pad2 && pad3 {
            if (v1 & 0x0F) != 0 {
                return Err("non-zero padding bits in base64 input".into());
            }
            out.push((v0 << 2) | (v1 >> 4));
        } else if pad3 {
            let v2 = decode_b64_char(chunk[2])?;
            if (v2 & 0x03) != 0 {
                return Err("non-zero padding bits in base64 input".into());
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push(((v1 & 0x0F) << 4) | (v2 >> 2));
        } else {
            let v2 = decode_b64_char(chunk[2])?;
            let v3 = decode_b64_char(chunk[3])?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push(((v1 & 0x0F) << 4) | (v2 >> 2));
            out.push(((v2 & 0x03) << 6) | v3);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip_and_strict_rejection() {
        for sample in [
            &[][..],
            b"f",
            b"fo",
            b"foo",
            b"foobar",
            &[0x00, 0xFF, 0xFE, 0x80, 0x7F],
        ] {
            let encoded = base64_encode(sample);
            assert_eq!(base64_decode(&encoded).unwrap(), sample);
        }
        for bad in [
            "abc",       // length not multiple of 4
            "ab!=",      // illegal char
            "ab==",      // non-zero pad bits (b = 27 = 0b011011)
            "abb=",      // non-zero pad bits (b = 27 = 0b011011)
            "AA==AAAA",  // padding before final chunk
            "AA=A",      // misplaced padding
            "A===",      // triple padding
            "AA BB",     // whitespace
        ] {
            assert!(base64_decode(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn scope_and_tool_list_are_complete() {
        assert_eq!(ASSET_GEN_TOOLS.len(), 7);
        assert_eq!(ASSET_GEN_OPS.len(), 7);
        let specs = tool_specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].0, TOOL_ASSET_GEN);
        assert!(is_asset_gen_tool(TOOL_ASSET_GEN));
        assert_eq!(required_scope(TOOL_ASSET_GEN), None);
        for &name in ASSET_GEN_TOOLS {
            assert!(is_asset_gen_tool(name));
            assert!(required_scope(name).is_some());
        }
        for &op in ASSET_GEN_OPS {
            let alias = op_tool_name(op).unwrap();
            assert!(ASSET_GEN_TOOLS.contains(&alias));
            assert_eq!(
                required_scope_for_call(
                    TOOL_ASSET_GEN,
                    &json_obj(vec![("op", JsonValue::String(op.into()))])
                ),
                required_scope(alias)
            );
        }
        assert_eq!(
            required_scope_for_call(TOOL_ASSET_GEN, &json_obj(vec![])),
            None
        );
        assert_eq!(
            required_scope_for_call(
                TOOL_ASSET_GEN,
                &json_obj(vec![("op", JsonValue::String("unknown".into()))])
            ),
            None
        );
        assert!(!is_asset_gen_tool("eval"));
        assert_eq!(required_scope("eval"), None);
        assert_eq!(
            required_scope(TOOL_PROVIDER_HEALTH),
            Some(PermissionScope::ReadOnly)
        );
        assert_eq!(
            required_scope(TOOL_JOB_STATUS),
            Some(PermissionScope::ReadOnly)
        );
        assert_eq!(
            required_scope(TOOL_CANCEL_JOB),
            Some(PermissionScope::SceneMutate)
        );
        assert_eq!(
            required_scope(TOOL_GENERATE_IMAGE),
            Some(PermissionScope::SceneMutate)
        );
    }

    #[test]
    fn with_provider_override_restores_none_active_provider() {
        use agent_api::asset_gen::{DeterministicMockProvider, MockProviderConfig, OFFLINE_PROVIDER_ID};

        let mut reg = AssetGenRegistry::new();
        reg.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
            provider_id: "mock_temp".to_string(),
            display_name: "Temp Mock".to_string(),
            ..Default::default()
        })));
        assert_eq!(reg.active_provider_id(), None);

        let args = json_obj(vec![
            ("prompt", JsonValue::String("crate".into())),
            ("provider_id", JsonValue::String("mock_temp".into())),
        ]);
        let res = dispatch(&mut reg, TOOL_GENERATE_IMAGE, &args, None);
        assert!(res.is_ok(), "override call should succeed: {res:?}");
        assert_eq!(reg.active_provider_id(), None);
        assert_eq!(reg.list_providers().len(), 1);
        let response = res.unwrap();
        let id = AssetGenJobId::from(response.get("job_id").unwrap().as_str().unwrap());
        assert_eq!(reg.job_status(&id).unwrap().provider_id, "mock_temp");
        assert_eq!(reg.active_provider_id(), None);

        // Also handle overriding to OFFLINE_PROVIDER_ID when it is not registered.
        let offline_args = json_obj(vec![
            ("prompt", JsonValue::String("crate".into())),
            ("provider_id", JsonValue::String(OFFLINE_PROVIDER_ID.into())),
        ]);
        let err = dispatch(&mut reg, TOOL_GENERATE_IMAGE, &offline_args, None);
        assert!(err.is_err(), "offline override should fail gracefully");
        assert_eq!(reg.active_provider_id(), None);
        assert_eq!(reg.list_providers().len(), 1);

        // Unknown override must leave active_provider_id as None.
        let bad_args = json_obj(vec![
            ("prompt", JsonValue::String("crate".into())),
            ("provider_id", JsonValue::String("no_such_provider".into())),
        ]);
        assert!(dispatch(&mut reg, TOOL_GENERATE_IMAGE, &bad_args, None).is_err());
        assert_eq!(reg.active_provider_id(), None);
        reg.set_active(OFFLINE_PROVIDER_ID).unwrap();
        let response = dispatch(&mut reg, TOOL_GENERATE_IMAGE, &args, None).unwrap();
        let next = AssetGenJobId::from(response.get("job_id").unwrap().as_str().unwrap());
        assert_ne!(id, next);
        assert_eq!(reg.active_provider_id(), Some(OFFLINE_PROVIDER_ID));
        assert_eq!(reg.job_status(&id).unwrap().provider_id, "mock_temp");
        assert_eq!(reg.job_status(&next).unwrap().provider_id, "mock_temp");
    }
}
