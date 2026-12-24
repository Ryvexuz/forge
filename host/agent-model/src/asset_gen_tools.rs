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
//! - structured JSON responses and actionable offline/provider errors that never crash
//!   the MCP server.

use std::collections::BTreeMap;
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

    fn save_target(&self, out_root: Option<&Path>) -> Result<Option<ValidatedPath>, ToolError> {
        match self.opt_str("save_rel_path")? {
            None => Ok(None),
            Some(rel) => {
                let root = require_out_root(out_root)?;
                validate_path_under_root(root, rel, true, "save_rel_path").map(Some)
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
    let resp = with_provider_override(registry, provider_id.as_deref(), |r| r.generate_image(&req))?;
    format_generation_response(&resp, save_target.as_ref())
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
    format_generation_response(&resp, save_target.as_ref())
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
    format_generation_response(&resp, save_target.as_ref())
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
    format_generation_response(&resp, save_target.as_ref())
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
    save_target: Option<&ValidatedPath>,
) -> Result<JsonValue, ToolError> {
    let mut artifact_values = Vec::with_capacity(resp.artifacts.len());
    let mut saved_paths = Vec::new();

    if let Some(target) = save_target
        && !resp.artifacts.is_empty()
    {
        for (idx, artifact) in resp.artifacts.iter().enumerate() {
            let dest = if idx == 0 {
                target.clone()
            } else {
                let derived_rel = derive_artifact_rel_path(&target.rel_path, artifact, idx);
                validate_path_under_root(&target.canon_root, &derived_rel, true, "save_rel_path")?
            };
            write_artifact_atomic(&dest, &artifact.bytes)?;
            let abs_str = dest.abs_path.display().to_string();
            let rel_str = dest.rel_path.clone();
            saved_paths.push(JsonValue::String(abs_str.clone()));
            artifact_values.push(artifact_json(artifact, Some((&abs_str, &rel_str))));
        }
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
    let warnings = resp
        .warnings
        .iter()
        .cloned()
        .map(JsonValue::String)
        .collect();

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
    let canon_root = fs::canonicalize(out_root)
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
                if is_last && !for_write && !meta.is_file() {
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
        let canon_file = fs::canonicalize(&abs_path)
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

fn ensure_parent_dirs_no_symlink(target: &ValidatedPath) -> Result<PathBuf, ToolError> {
    let mut cur = target.canon_root.clone();
    let parent_count = target.rel_components.len().saturating_sub(1);
    for seg in target.rel_components.iter().take(parent_count) {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(invalid("`save_rel_path` must not traverse symlinks"));
                }
                if !meta.is_dir() {
                    return Err(invalid(format!(
                        "`save_rel_path` parent component `{seg}` is not a directory"
                    )));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(&cur) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        let meta = fs::symlink_metadata(&cur).map_err(|err| {
                            ToolError::Tool(write_error_json(format!(
                                "cannot inspect created directory {}: {err}",
                                cur.display()
                            )))
                        })?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err(invalid("`save_rel_path` must not traverse symlinks"));
                        }
                    }
                    Err(e) => {
                        return Err(ToolError::Tool(write_error_json(format!(
                            "cannot create directory {}: {e}",
                            cur.display()
                        ))));
                    }
                }
            }
            Err(e) => {
                return Err(ToolError::Tool(write_error_json(format!(
                    "cannot inspect directory {}: {e}",
                    cur.display()
                ))));
            }
        }
    }
    Ok(cur)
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

fn write_artifact_atomic(target: &ValidatedPath, bytes: &[u8]) -> Result<(), ToolError> {
    let parent = ensure_parent_dirs_no_symlink(target)?;
    if let Ok(meta) = fs::symlink_metadata(&target.abs_path) {
        if meta.file_type().is_symlink() {
            return Err(invalid("`save_rel_path` must not target a symlink"));
        }
        if meta.is_dir() {
            return Err(invalid("`save_rel_path` destination is a directory"));
        }
    }
    let file_name = target
        .rel_components
        .last()
        .map(String::as_str)
        .unwrap_or("artifact");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let io_err = |e: io::Error| ToolError::Tool(write_error_json(format!("write failed: {e}")));

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(io_err)?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = write_res.and_then(|()| fs::rename(&tmp, &target.abs_path)) {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(e));
    }
    Ok(())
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
