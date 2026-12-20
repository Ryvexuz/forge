//! Four-tool MCP server (`eval`, `inspect`, `tx`, `export`) over `agent_api::mcp` JSON-RPC framing.
//!
//! Policy gate (before any work): known tool -> not in `--deny` -> required `PermissionScope`
//! granted -> export root configured (file writes only). `inspect` and `tx status` need
//! `read_only`; `eval`, mutating `tx` ops and `export` need `scene_mutate`. The default grant is
//! read-only, so a server started without `--grant` can look but never change or write anything.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use agent_api::asset_gen::AssetGenRegistry;
use agent_api::mcp::{
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, json_obj,
    negotiate_mcp_version, parse_rpc_line, rpc_error, rpc_result,
};
use agent_api::{JsonValue, PermissionScope};

use crate::error::{ErrorCode, ModelError};
use crate::eval::valid_label;
use crate::export::{
    ExportFormat, ExportOptions, export_with_root, parse_step_schema, preview_with_root,
};
use crate::inspect::{InspectRequest, inspect};
use crate::preview::{PreviewOptions, View, parse_views};
use crate::session::{EvalOptions, ModelSession};
use crate::tx::TxOp;

/// JSON-RPC error for policy refusals (same value as the studio agent bridge).
pub const POLICY_DENIED: i64 = -32001;
/// JSON-RPC error for calls before `initialize`.
pub const NOT_INITIALIZED: i64 = -32003;
/// Longest accepted request line in bytes.
pub const MAX_LINE_BYTES: usize = 1 << 20;
/// Maximum fused exports per eval.
pub const MAX_FUSED_EXPORTS: usize = 16;
/// File stem of the `eval preview:true` sheet.
pub const PREVIEW_STEM: &str = "preview";

/// Server policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub scopes: BTreeSet<PermissionScope>,
    pub deny: BTreeSet<String>,
    pub out_root: Option<PathBuf>,
    /// `out_root` is a subdirectory the server owns (e.g. the studio's `<out>/agent-model`):
    /// it is created lazily, just before the first validated write, under an existing parent,
    /// and a symlink or non-directory at that path is refused.
    pub create_out_root: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            scopes: BTreeSet::from([PermissionScope::ReadOnly]),
            deny: BTreeSet::new(),
            out_root: None,
            create_out_root: false,
        }
    }
}

/// Export formats accepted by `export` and `eval` `out`.
const FORMATS: &[&str] = &["step", "stl", "dxf", "png", "3mf", "obj", "usda", "usdz"];

const EVAL_DESC: &str = "One .fmodel transaction (compact diff; errors roll back). \
`name = expr`; `a | op(...)` pipes a into op; units mm (cm, m, in; deg). \
Solids: box(dx,dy,dz,at=), cylinder(d,h,at=), sphere(d), extrude(profile,h), revolve(profile,deg); profiles rect(w,h), circle(d), [(x,y),...]. \
Ops: union/cut/intersect(b), holes(d, at=[(x,y)], through=true|depth=h), move(dx,dy,dz), rotate(z,deg), to_mesh(), \
fillet(r, edges=SEL), chamfer(d, edges=SEL), bore(d, through=true), on(base.top), align(x, center, base), mirror(x), pattern_linear(n, dx=), pattern_radial(n). \
SEL: vertical, top.outer_rim, feature(\"boss\").base_junction, a & !b. \
Also kernel brep|mesh, name(part,\"label\"). Docs: inspect topic=dsl|selectors.";

fn s(desc: &str) -> JsonValue {
    json_obj(vec![
        ("type", JsonValue::String("string".into())),
        ("description", JsonValue::String(desc.into())),
    ])
}

fn e(values: &[&str]) -> JsonValue {
    json_obj(vec![
        ("type", JsonValue::String("string".into())),
        (
            "enum",
            JsonValue::Array(
                values
                    .iter()
                    .map(|v| JsonValue::String((*v).into()))
                    .collect(),
            ),
        ),
    ])
}

fn t(ty: &str) -> JsonValue {
    json_obj(vec![("type", JsonValue::String(ty.into()))])
}

/// An object schema; an empty `required` list is omitted (JSON Schema's default).
fn schema(props: Vec<(&str, JsonValue)>, required: &[&str]) -> JsonValue {
    let mut fields = vec![
        ("type", JsonValue::String("object".into())),
        ("properties", json_obj(props)),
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

/// `(name, description, inputSchema)` for the four tools.
pub fn tool_specs() -> Vec<(&'static str, &'static str, JsonValue)> {
    vec![
        (
            "eval",
            EVAL_DESC,
            schema(
                vec![
                    ("code", s("DSL source")),
                    ("strict", t("boolean")),
                    ("detail", e(&["compact", "full"])),
                    ("expected_rev", t("integer")),
                    ("preview", t("boolean")),
                    ("check_interference", t("boolean")),
                    (
                        "out",
                        json_obj(vec![
                            ("type", JsonValue::String("array".into())),
                            (
                                "description",
                                JsonValue::String("written after commit".into()),
                            ),
                            (
                                "items",
                                schema(
                                    vec![
                                        ("part", t("string")),
                                        ("format", e(FORMATS)),
                                        ("name", t("string")),
                                    ],
                                    &["part", "format"],
                                ),
                            ),
                        ]),
                    ),
                ],
                &["code"],
            ),
        ),
        (
            "inspect",
            "Read-only (select: selector dry run; topic: docs).",
            schema(
                vec![
                    (
                        "what",
                        e(&[
                            "part", "history", "kernel", "features", "lint", "select", "contacts",
                            "print", "uv", "topics",
                        ]),
                    ),
                    ("part", t("string")),
                    ("selector", t("string")),
                    ("near_gap", t("number")),
                    ("topic", t("string")),
                    ("detail", e(&["compact", "full"])),
                ],
                &[],
            ),
        ),
        (
            "tx",
            "Session undo/redo; rollback(name?) to a checkpoint.",
            schema(
                vec![
                    (
                        "op",
                        e(&["checkpoint", "rollback", "undo", "redo", "reset", "status"]),
                    ),
                    ("name", t("string")),
                    ("expected_rev", t("integer")),
                ],
                &["op"],
            ),
        ),
        (
            "export",
            "Write part (* = all) to --out as <name>.<format>; views front,top,right,iso.",
            schema(
                vec![
                    ("part", t("string")),
                    ("format", e(FORMATS)),
                    ("name", t("string")),
                    ("step_schema", e(&["ap214", "ap203", "ap242"])),
                    ("views", t("array")),
                ],
                &["part", "format"],
            ),
        ),
    ]
}

/// `(name, description, inputSchema)` for the four core modeling tools plus the seven
/// asset-generation tools served by [`McpServer`].
pub fn all_tool_specs() -> Vec<(&'static str, &'static str, JsonValue)> {
    let mut specs = tool_specs();
    specs.extend(crate::asset_gen_tools::tool_specs());
    specs
}

fn encode_tools_list(specs: Vec<(&'static str, &'static str, JsonValue)>) -> JsonValue {
    let tools = specs
        .into_iter()
        .map(|(name, description, input)| {
            json_obj(vec![
                ("name", JsonValue::String(name.into())),
                ("description", JsonValue::String(description.into())),
                ("inputSchema", input),
            ])
        })
        .collect();
    json_obj(vec![("tools", JsonValue::Array(tools))])
}

/// The `tools/list` result for the four core modeling tools (`eval`, `inspect`, `tx`, `export`).
pub fn tools_list() -> JsonValue {
    encode_tools_list(tool_specs())
}

/// The full `tools/list` result served by [`McpServer`] (modeling + asset-gen tools).
pub fn server_tools_list() -> JsonValue {
    encode_tools_list(all_tool_specs())
}

/// A refused or failed tool call.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolError {
    /// JSON-RPC level error: `(code, message, kind)` (policy, invalid params).
    Rpc(i64, String, &'static str),
    /// The tool ran and failed; the payload is the structured error (`isError: true`).
    Tool(JsonValue),
}

fn invalid(msg: impl Into<String>) -> ToolError {
    ToolError::Rpc(INVALID_PARAMS, msg.into(), "invalid_params")
}

fn tool_err(e: &ModelError, rolled_back: bool) -> ToolError {
    ToolError::Tool(e.to_json(rolled_back))
}

fn tool_result(value: JsonValue, is_error: bool) -> JsonValue {
    let text = foundation::json::to_json_compact(&value).unwrap_or_else(|_| "null".into());
    json_obj(vec![
        (
            "content",
            JsonValue::Array(vec![json_obj(vec![
                ("type", JsonValue::String("text".into())),
                ("text", JsonValue::String(text)),
            ])]),
        ),
        ("isError", JsonValue::Bool(is_error)),
        ("structuredContent", value),
    ])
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

    fn str(&self, k: &str) -> Result<Option<&'a str>, ToolError> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_str()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a string"))),
        }
    }

    fn bool(&self, k: &str) -> Result<Option<bool>, ToolError> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_bool()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a boolean"))),
        }
    }

    fn u64(&self, k: &str) -> Result<Option<u64>, ToolError> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a non-negative integer"))),
        }
    }

    fn f64(&self, k: &str) -> Result<Option<f64>, ToolError> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_f64()
                .filter(|x| x.is_finite())
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a finite number"))),
        }
    }

    /// `[x, y, z]` of finite numbers.
    fn vec3(&self, k: &str) -> Result<Option<[f64; 3]>, ToolError> {
        let Some(v) = self.map.get(k).filter(|v| !matches!(v, JsonValue::Null)) else {
            return Ok(None);
        };
        let bad = || invalid(format!("`{k}` must be an array of three finite numbers"));
        let JsonValue::Array(items) = v else {
            return Err(bad());
        };
        if items.len() != 3 {
            return Err(bad());
        }
        let mut out = [0.0; 3];
        for (o, it) in out.iter_mut().zip(items) {
            *o = it.as_f64().filter(|x| x.is_finite()).ok_or_else(bad)?;
        }
        Ok(Some(out))
    }

    fn views(&self) -> Result<Vec<View>, ToolError> {
        let names = match self.map.get("views") {
            None | Some(JsonValue::Null) => return Ok(View::ALL.to_vec()),
            Some(JsonValue::Array(items)) => items
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| invalid("`views` must be an array of strings"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(invalid("`views` must be an array of strings")),
        };
        parse_views(Some(&names)).map_err(|e| tool_err(&e, false))
    }

    /// `seam_angle_deg` / `margin` over the defaults, validated (before anything commits).
    fn uv(&self) -> Result<crate::uv::UvOptions, ToolError> {
        let d = crate::uv::UvOptions::default();
        let o = crate::uv::UvOptions {
            seam_angle_deg: self.f64("seam_angle_deg")?.unwrap_or(d.seam_angle_deg),
            margin: self.f64("margin")?.unwrap_or(d.margin),
        };
        o.validate().map_err(|e| tool_err(&e, false))?;
        Ok(o)
    }

    fn full(&self) -> Result<bool, ToolError> {
        match self.str("detail")? {
            None | Some("compact") => Ok(false),
            Some("full") => Ok(true),
            Some(o) => Err(invalid(format!("detail `{o}` must be compact or full"))),
        }
    }
}

/// One validated `eval` `out` entry.
struct FusedExport {
    part: String,
    format: ExportFormat,
    stem: Option<String>,
    views: Vec<View>,
    uv: crate::uv::UvOptions,
}

/// Stateful stdio MCP server around one [`ModelSession`].
pub struct McpServer {
    session: ModelSession,
    cfg: ServerConfig,
    asset_gen: AssetGenRegistry,
    initialized: bool,
}

impl McpServer {
    pub fn new(session: ModelSession, cfg: ServerConfig) -> Self {
        Self {
            session,
            cfg,
            asset_gen: AssetGenRegistry::with_offline_default(),
            initialized: false,
        }
    }

    /// Replaces the asset-generation provider registry (e.g. for mock providers or adapters).
    pub fn with_asset_gen_registry(mut self, registry: AssetGenRegistry) -> Self {
        self.asset_gen = registry;
        self
    }

    /// Shared access to the asset-generation provider registry.
    pub fn asset_gen_registry(&self) -> &AssetGenRegistry {
        &self.asset_gen
    }

    /// Mutable access to the asset-generation provider registry.
    pub fn asset_gen_registry_mut(&mut self) -> &mut AssetGenRegistry {
        &mut self.asset_gen
    }

    pub fn session(&self) -> &ModelSession {
        &self.session
    }

    /// Handles one JSON-RPC line; returns the reply (notifications get none).
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        if line.len() > MAX_LINE_BYTES {
            return Some(rpc_error(
                JsonValue::Null,
                INVALID_REQUEST,
                "request line too long",
                None,
            ));
        }
        let req = match parse_rpc_line(line) {
            Ok(v) => v,
            Err(msg) => return Some(rpc_error(JsonValue::Null, PARSE_ERROR, &msg, None)),
        };
        let id = req.get("id").cloned();
        if req.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
            return Some(rpc_error(
                id.unwrap_or(JsonValue::Null),
                INVALID_REQUEST,
                "jsonrpc must be \"2.0\"",
                None,
            ));
        }
        let Some(method) = req.get("method").and_then(JsonValue::as_str) else {
            return Some(rpc_error(
                id.unwrap_or(JsonValue::Null),
                INVALID_REQUEST,
                "missing method",
                None,
            ));
        };
        let params = req
            .get("params")
            .cloned()
            .unwrap_or_else(|| json_obj(vec![]));
        let result = self.dispatch(method, &params);
        let id = id?;
        Some(match result {
            Ok(v) => rpc_result(id, v),
            Err(ToolError::Rpc(code, msg, kind)) => rpc_error(
                id,
                code,
                &msg,
                Some(json_obj(vec![("code", JsonValue::String(kind.into()))])),
            ),
            Err(ToolError::Tool(v)) => rpc_result(id, tool_result(v, true)),
        })
    }

    fn dispatch(&mut self, method: &str, params: &JsonValue) -> Result<JsonValue, ToolError> {
        match method {
            "initialize" => {
                self.initialized = true;
                let version = params.get("protocolVersion").and_then(JsonValue::as_str);
                Ok(json_obj(vec![
                    ("protocolVersion", JsonValue::String(negotiate_mcp_version(version).into())),
                    (
                        "capabilities",
                        json_obj(vec![(
                            "tools",
                            json_obj(vec![("listChanged", JsonValue::Bool(false))]),
                        )]),
                    ),
                    (
                        "serverInfo",
                        json_obj(vec![
                            ("name", JsonValue::String("forge-model".into())),
                            ("version", JsonValue::String(env!("CARGO_PKG_VERSION").into())),
                        ]),
                    ),
                    (
                        "instructions",
                        JsonValue::String(
                            "Forge agent modeling: eval DSL, inspect, tx, export. Docs: inspect topic=dsl."
                                .into(),
                        ),
                    ),
                ]))
            }
            "notifications/initialized" | "ping" => Ok(json_obj(vec![])),
            _ if !self.initialized => Err(ToolError::Rpc(
                NOT_INITIALIZED,
                "call initialize first".into(),
                "not_initialized",
            )),
            "tools/list" => Ok(server_tools_list()),
            "tools/call" => {
                let name = params
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| invalid("tools/call needs a tool name"))?
                    .to_string();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json_obj(vec![]));
                self.call_tool(&name, &args).map(|v| tool_result(v, false))
            }
            _ => Err(ToolError::Rpc(
                METHOD_NOT_FOUND,
                format!("unknown method '{method}'"),
                "method_not_found",
            )),
        }
    }

    fn authorize(&self, tool: &str, scope: PermissionScope) -> Result<(), ToolError> {
        if self.cfg.deny.contains(tool) {
            return Err(ToolError::Rpc(
                POLICY_DENIED,
                format!("tool '{tool}' is denied by --deny"),
                "policy_denied",
            ));
        }
        if !self.cfg.scopes.contains(&scope) {
            return Err(ToolError::Rpc(
                POLICY_DENIED,
                format!(
                    "scope '{}' is not granted (start with --grant {})",
                    scope.as_str(),
                    scope.as_str()
                ),
                "policy_denied",
            ));
        }
        Ok(())
    }

    fn out_root(&self) -> Result<PathBuf, ToolError> {
        self.cfg.out_root.clone().ok_or_else(|| {
            ToolError::Rpc(
                POLICY_DENIED,
                "no export root granted (start with --out <dir>)".into(),
                "policy_denied",
            )
        })
    }

    /// Checks the export root (`create`: false) or makes it ready for a write (`create`: true,
    /// which creates an owned root that does not exist yet). Never follows a symlinked owned root.
    fn export_root(&self, create: bool) -> Result<PathBuf, ModelError> {
        let root =
            self.cfg.out_root.clone().ok_or_else(|| {
                ModelError::new(ErrorCode::PathRejected, "no export root granted")
            })?;
        let not_dir = |what: &str| {
            ModelError::new(
                ErrorCode::PathRejected,
                format!("export root {} is {what}", root.display()),
            )
            .with_hint("restart the server with --out pointing at a directory")
        };
        let unusable = |err: &dyn std::fmt::Display| {
            ModelError::new(
                ErrorCode::PathRejected,
                format!("export root {} is unusable: {err}", root.display()),
            )
            .with_hint("create the directory or restart the server with a valid --out")
        };
        if self.cfg.create_out_root {
            match std::fs::symlink_metadata(&root) {
                Ok(m) if m.file_type().is_symlink() => return Err(not_dir("a symlink")),
                Ok(m) if !m.is_dir() => return Err(not_dir("not a directory")),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !root.parent().is_some_and(Path::is_dir) {
                        return Err(unusable(&e));
                    }
                    if create {
                        // `create_dir` (not `_all`) fails if anything appeared at the path.
                        std::fs::create_dir(&root).map_err(|e| {
                            ModelError::new(
                                ErrorCode::ExportError,
                                format!("cannot create {}: {e}", root.display()),
                            )
                        })?;
                    }
                    return Ok(root);
                }
                Err(e) => return Err(unusable(&e)),
            }
        }
        match std::fs::canonicalize(&root) {
            Ok(r) if r.is_dir() => Ok(root),
            Ok(_) => Err(not_dir("not a directory")),
            Err(e) => Err(unusable(&e)),
        }
    }

    /// Mutable access for embedders (e.g. the desktop-studio bridge).
    pub fn session_mut(&mut self) -> &mut ModelSession {
        &mut self.session
    }

    /// The server policy.
    pub fn config(&self) -> &ServerConfig {
        &self.cfg
    }

    /// The scope a call needs: `read_only` for `inspect`, `tx status`, `asset_job_status` and
    /// `asset_provider_health`; `scene_mutate` for `eval`, mutating `tx` ops, `export` and the
    /// mutating asset-gen tools. `None` for unknown tools or tx ops.
    pub fn required_scope(name: &str, args: &JsonValue) -> Option<PermissionScope> {
        match name {
            "inspect" => Some(PermissionScope::ReadOnly),
            "eval" | "export" => Some(PermissionScope::SceneMutate),
            "tx" => {
                let op = TxOp::parse(args.get("op").and_then(JsonValue::as_str)?)?;
                Some(if op.mutates() {
                    PermissionScope::SceneMutate
                } else {
                    PermissionScope::ReadOnly
                })
            }
            _ => crate::asset_gen_tools::required_scope(name),
        }
    }

    /// Runs one tool by name with JSON arguments, after this server's own policy gate (also
    /// used by tests, the CLI and embedders that run their own gate first).
    pub fn call_tool(&mut self, name: &str, args: &JsonValue) -> Result<JsonValue, ToolError> {
        match name {
            "eval" => {
                self.authorize(name, PermissionScope::SceneMutate)?;
                let a = Args::new(
                    args,
                    &[
                        "code",
                        "strict",
                        "detail",
                        "expected_rev",
                        "out",
                        "check_interference",
                        "preview",
                    ],
                )?;
                let code = a.str("code")?.ok_or_else(|| invalid("eval needs `code`"))?;
                let preview = a.bool("preview")? == Some(true);
                let opts = EvalOptions {
                    strict: a.bool("strict")?.unwrap_or(true),
                    full: a.full()?,
                    expected_rev: a.u64("expected_rev")?,
                    check_interference: a.bool("check_interference")?.unwrap_or(false),
                };
                let targets = self.parse_fused_exports(a.map.get("out"))?;
                if preview {
                    // Same checks as a fused export, before anything commits.
                    self.authorize("export", PermissionScope::SceneMutate)?;
                    self.out_root()?;
                    let root = self.export_root(false).map_err(|e| tool_err(&e, false))?;
                    if root.is_dir() {
                        crate::export::sandboxed_path(&root, PREVIEW_STEM, "png")
                            .map_err(|e| tool_err(&e, false))?;
                    }
                }
                let mut diff = self
                    .session
                    .eval(code, &opts)
                    .map_err(|e| tool_err(&e, true))?;
                let mut failed = false;
                if !targets.is_empty() {
                    let (records, f) = self.run_fused_exports(&targets);
                    failed |= f;
                    if let JsonValue::Object(m) = &mut diff {
                        m.insert("exports".into(), JsonValue::Array(records));
                    }
                }
                if preview {
                    let rec = preview_with_root(
                        &self.session,
                        PREVIEW_STEM,
                        &PreviewOptions::default(),
                        || self.export_root(true),
                    );
                    if let JsonValue::Object(m) = &mut diff {
                        match rec {
                            Ok(r) => {
                                m.insert(
                                    "preview_path".into(),
                                    JsonValue::String(r.path.display().to_string()),
                                );
                                m.insert("preview_sha256".into(), JsonValue::String(r.sha256));
                            }
                            Err(e) => {
                                failed = true;
                                m.insert("preview_error".into(), e.to_json(false));
                            }
                        }
                    }
                }
                if failed {
                    // The eval stays committed (`ok` and `rev` describe it); `isError` flags
                    // that an `exports` entry or the preview failed.
                    return Err(ToolError::Tool(diff));
                }
                Ok(diff)
            }
            "inspect" => {
                self.authorize(name, PermissionScope::ReadOnly)?;
                let a = Args::new(
                    args,
                    &[
                        "what",
                        "part",
                        "topic",
                        "detail",
                        "selector",
                        "near_gap",
                        "overhang_deg",
                        "min_wall_mm",
                        "build_volume_mm",
                        "seam_angle_deg",
                        "margin",
                    ],
                )?;
                let req = InspectRequest {
                    what: a.str("what")?.map(str::to_string),
                    part: a.str("part")?.map(str::to_string),
                    topic: a.str("topic")?.map(str::to_string),
                    selector: a.str("selector")?.map(str::to_string),
                    full: a.full()?,
                    near_gap: a.f64("near_gap")?,
                    overhang_deg: a.f64("overhang_deg")?,
                    min_wall_mm: a.f64("min_wall_mm")?,
                    build_volume_mm: a.vec3("build_volume_mm")?,
                    seam_angle_deg: a.f64("seam_angle_deg")?,
                    margin: a.f64("margin")?,
                };
                inspect(&self.session, &req).map_err(|e| tool_err(&e, false))
            }
            "tx" => {
                let a = Args::new(args, &["op", "name", "expected_rev"])?;
                let op_s = a.str("op")?.ok_or_else(|| invalid("tx needs `op`"))?;
                let op = TxOp::parse(op_s).ok_or_else(|| {
                    invalid(format!(
                        "unknown tx op `{op_s}` (checkpoint, rollback, undo, redo, reset, status)"
                    ))
                })?;
                let scope = if op.mutates() {
                    PermissionScope::SceneMutate
                } else {
                    PermissionScope::ReadOnly
                };
                self.authorize(name, scope)?;
                self.session
                    .tx(op, a.str("name")?, a.u64("expected_rev")?)
                    .map_err(|e| tool_err(&e, false))
            }
            "export" => {
                self.authorize(name, PermissionScope::SceneMutate)?;
                self.out_root()?;
                let a = Args::new(
                    args,
                    &[
                        "part",
                        "format",
                        "name",
                        "step_schema",
                        "views",
                        "seam_angle_deg",
                        "margin",
                    ],
                )?;
                let part = a
                    .str("part")?
                    .ok_or_else(|| invalid("export needs `part`"))?;
                let fmt = a
                    .str("format")?
                    .ok_or_else(|| invalid("export needs `format`"))?;
                let format = ExportFormat::parse(fmt).map_err(|e| tool_err(&e, false))?;
                let opts = ExportOptions {
                    step_schema: parse_step_schema(a.str("step_schema")?)
                        .map_err(|e| tool_err(&e, false))?,
                    views: a.views()?,
                    uv: a.uv()?,
                    ..ExportOptions::default()
                };
                self.export_root(false).map_err(|e| tool_err(&e, false))?;
                export_with_root(&self.session, part, format, a.str("name")?, &opts, || {
                    self.export_root(true)
                })
                .map(|r| r.to_json())
                .map_err(|e| tool_err(&e, false))
            }
            name if crate::asset_gen_tools::is_asset_gen_tool(name) => {
                let scope = crate::asset_gen_tools::required_scope(name)
                    .ok_or_else(|| invalid(format!("unknown tool '{name}'")))?;
                self.authorize(name, scope)?;
                crate::asset_gen_tools::dispatch(
                    &mut self.asset_gen,
                    name,
                    args,
                    self.cfg.out_root.as_deref(),
                )
            }
            other => Err(invalid(format!(
                "unknown tool '{other}' (eval, inspect, tx, export, {})",
                crate::asset_gen_tools::ASSET_GEN_TOOLS.join(", ")
            ))),
        }
    }

    fn parse_fused_exports(&self, out: Option<&JsonValue>) -> Result<Vec<FusedExport>, ToolError> {
        let items = match out {
            None | Some(JsonValue::Null) => return Ok(Vec::new()),
            Some(JsonValue::Array(items)) => items,
            Some(_) => return Err(invalid("`out` must be an array of {part, format, name?}")),
        };
        if items.len() > MAX_FUSED_EXPORTS {
            return Err(invalid(format!(
                "at most {MAX_FUSED_EXPORTS} exports per eval"
            )));
        }
        if items.is_empty() {
            return Ok(Vec::new());
        }
        self.authorize("export", PermissionScope::SceneMutate)?;
        self.out_root()?;
        // The root must be usable (an owned root may still be pending) before anything commits.
        self.export_root(false).map_err(|e| tool_err(&e, false))?;
        let mut out = Vec::with_capacity(items.len());
        for it in items {
            let a = Args::new(
                it,
                &[
                    "part",
                    "format",
                    "name",
                    "views",
                    "seam_angle_deg",
                    "margin",
                ],
            )?;
            let part = a
                .str("part")?
                .ok_or_else(|| invalid("each `out` entry needs `part`"))?;
            let fmt = a
                .str("format")?
                .ok_or_else(|| invalid("each `out` entry needs `format`"))?;
            let format = ExportFormat::parse(fmt).map_err(|e| tool_err(&e, false))?;
            let stem = a.str("name")?;
            // Without `name` the file stem falls back to the part's label (validated when set)
            // or its name, so the part name must be a valid stem too.
            let fallback = crate::export::default_stem(&self.session, part);
            let effective = stem.unwrap_or(&fallback);
            if !valid_label(effective) {
                let e = ModelError::new(
                    ErrorCode::PathRejected,
                    format!("export name `{effective}` is not a valid file stem"),
                )
                .with_hint(if stem.is_some() {
                    "use 1-64 characters from [A-Za-z0-9_-]"
                } else {
                    "the part name is used as the file stem; pass name=\"...\" with 1-64 characters from [A-Za-z0-9_-]"
                });
                return Err(tool_err(&e, false));
            }
            out.push(FusedExport {
                part: part.to_string(),
                format,
                stem: stem.map(str::to_string),
                views: a.views()?,
                uv: a.uv()?,
            });
        }
        Ok(out)
    }

    /// Runs the exports after a committed eval; returns the records and whether any failed.
    fn run_fused_exports(&self, targets: &[FusedExport]) -> (Vec<JsonValue>, bool) {
        if self.cfg.out_root.is_none() {
            return (Vec::new(), true);
        }
        let mut failed = false;
        let records = targets
            .iter()
            .map(|t| {
                let opts = ExportOptions {
                    views: t.views.clone(),
                    uv: t.uv,
                    ..ExportOptions::default()
                };
                match export_with_root(
                    &self.session,
                    &t.part,
                    t.format,
                    t.stem.as_deref(),
                    &opts,
                    || self.export_root(true),
                ) {
                    Ok(r) => r.to_json(),
                    Err(e) => {
                        failed = true;
                        e.to_json(false)
                    }
                }
            })
            .collect();
        (records, failed)
    }

    /// Serves newline-delimited JSON-RPC until end of input, flushing each reply.
    ///
    /// Reads at most [`MAX_LINE_BYTES`] + 1 bytes per line: longer lines are discarded and
    /// answered with `INVALID_REQUEST`, non-UTF-8 lines with `PARSE_ERROR`.
    pub fn serve<R: BufRead, W: Write>(
        &mut self,
        mut input: R,
        mut output: W,
    ) -> std::io::Result<()> {
        loop {
            let mut raw = Vec::new();
            let read = (&mut input)
                .take(MAX_LINE_BYTES as u64 + 1)
                .read_until(b'\n', &mut raw)?;
            if read == 0 {
                return Ok(());
            }
            let reply = if raw.len() > MAX_LINE_BYTES && !raw.ends_with(b"\n") {
                discard_line(&mut input)?;
                Some(rpc_error(
                    JsonValue::Null,
                    INVALID_REQUEST,
                    "request line too long",
                    None,
                ))
            } else {
                match std::str::from_utf8(&raw) {
                    Ok(line) if line.trim().is_empty() => None,
                    Ok(line) => self.handle_line(line.trim_end_matches(['\n', '\r'])),
                    Err(_) => Some(rpc_error(
                        JsonValue::Null,
                        PARSE_ERROR,
                        "request is not UTF-8",
                        None,
                    )),
                }
            };
            if let Some(reply) = reply {
                output.write_all(reply.as_bytes())?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
    }
}

/// Skips input up to and including the next newline (or end of input).
fn discard_line<R: BufRead>(input: &mut R) -> std::io::Result<()> {
    loop {
        let buf = match input.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(());
        }
        if let Some(end) = buf.iter().position(|&b| b == b'\n') {
            input.consume(end + 1);
            return Ok(());
        }
        let len = buf.len();
        input.consume(len);
    }
}
