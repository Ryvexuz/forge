//! Four-tool MCP server (`eval`, `inspect`, `tx`, `export`) over `agent_api::mcp` JSON-RPC framing.
//!
//! Policy gate (before any work): known tool -> not in `--deny` -> required `PermissionScope`
//! granted -> export root configured (file writes only). `inspect` and `tx status` need
//! `read_only`; `eval`, mutating `tx` ops and `export` need `scene_mutate`. The default grant is
//! read-only, so a server started without `--grant` can look but never change or write anything.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;

use agent_api::mcp::{
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, json_obj,
    negotiate_mcp_version, parse_rpc_line, rpc_error, rpc_result,
};
use agent_api::{JsonValue, PermissionScope};

use crate::error::{ErrorCode, ModelError};
use crate::eval::valid_label;
use crate::export::{ExportFormat, export_to, parse_step_schema};
use crate::inspect::{InspectRequest, inspect};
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

/// Server policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub scopes: BTreeSet<PermissionScope>,
    pub deny: BTreeSet<String>,
    pub out_root: Option<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            scopes: BTreeSet::from([PermissionScope::ReadOnly]),
            deny: BTreeSet::new(),
            out_root: None,
        }
    }
}

const EVAL_DESC: &str = "Run .fmodel DSL as one transaction. Returns a compact diff {rev, changed, <part>:{kernel, bbox_mm, volume_mm3, faces, d_*}}; errors roll back with {ok:false, code, line, hint}. \
Syntax: `name = expr`, `a | op(...)` pipes a into op, units mm (cm, m, in; deg). \
Solids: box(dx,dy,dz,at=(x,y,z)), cylinder(d,h,at=), sphere(d), extrude(profile,h), revolve(profile,deg); profiles rect(w,h), circle(d), [(x,y),...]. \
Ops: union/cut/intersect(b), holes(d, at=[(x,y)], through=true|depth=h), move(dx,dy,dz), rotate(z,deg), to_mesh(), \
fillet(r, edges=SEL), chamfer(d, edges=SEL), bore(d, through=true), on(base.top), align(x, center, base), mirror(x), pattern_linear(n, dx=), pattern_radial(n). \
SEL: vertical, top.outer_rim, feature(\"boss\").base_junction, a & !b. \
Also: kernel brep|mesh, name(part,\"label\"). Docs: inspect topic=dsl|selectors.";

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

fn schema(props: Vec<(&str, JsonValue)>, required: &[&str]) -> JsonValue {
    json_obj(vec![
        ("type", JsonValue::String("object".into())),
        ("properties", json_obj(props)),
        (
            "required",
            JsonValue::Array(
                required
                    .iter()
                    .map(|r| JsonValue::String((*r).into()))
                    .collect(),
            ),
        ),
    ])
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
                    (
                        "out",
                        json_obj(vec![
                            ("type", JsonValue::String("array".into())),
                            (
                                "description",
                                JsonValue::String("exports run after commit".into()),
                            ),
                            (
                                "items",
                                schema(
                                    vec![
                                        ("part", t("string")),
                                        ("format", e(&["step", "stl"])),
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
            "Read-only: part summary, history, kernel, features, lint, select (selector dry run), or docs (topics).",
            schema(
                vec![
                    (
                        "what",
                        e(&[
                            "part", "history", "kernel", "features", "lint", "select", "topics",
                        ]),
                    ),
                    ("part", t("string")),
                    ("selector", t("string")),
                    ("topic", t("string")),
                    ("detail", e(&["compact", "full"])),
                ],
                &[],
            ),
        ),
        (
            "tx",
            "Transactions: checkpoint(name), rollback(name?), undo, redo, reset, status.",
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
            "Write a part under the --out root as <name>.step|stl. Returns {path, bytes, format, sha256}.",
            schema(
                vec![
                    ("part", t("string")),
                    ("format", e(&["step", "stl"])),
                    ("name", s("file stem [A-Za-z0-9_-]")),
                    ("step_schema", e(&["ap214", "ap203", "ap242"])),
                ],
                &["part", "format"],
            ),
        ),
    ]
}

/// The `tools/list` result.
pub fn tools_list() -> JsonValue {
    let tools = tool_specs()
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

enum Refusal {
    Rpc(i64, String, &'static str),
    Tool(JsonValue),
}

fn invalid(msg: impl Into<String>) -> Refusal {
    Refusal::Rpc(INVALID_PARAMS, msg.into(), "invalid_params")
}

fn tool_err(e: &ModelError, rolled_back: bool) -> Refusal {
    Refusal::Tool(e.to_json(rolled_back))
}

fn tool_result(value: JsonValue, is_error: bool) -> JsonValue {
    let text = agent_api::to_json_canonical(&value).unwrap_or_else(|_| "null".into());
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
    fn new(v: &'a JsonValue, allowed: &[&str]) -> Result<Self, Refusal> {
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

    fn str(&self, k: &str) -> Result<Option<&'a str>, Refusal> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_str()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a string"))),
        }
    }

    fn bool(&self, k: &str) -> Result<Option<bool>, Refusal> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_bool()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a boolean"))),
        }
    }

    fn u64(&self, k: &str) -> Result<Option<u64>, Refusal> {
        match self.map.get(k) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .map(Some)
                .ok_or_else(|| invalid(format!("`{k}` must be a non-negative integer"))),
        }
    }

    fn full(&self) -> Result<bool, Refusal> {
        match self.str("detail")? {
            None | Some("compact") => Ok(false),
            Some("full") => Ok(true),
            Some(o) => Err(invalid(format!("detail `{o}` must be compact or full"))),
        }
    }
}

/// Stateful stdio MCP server around one [`ModelSession`].
pub struct McpServer {
    session: ModelSession,
    cfg: ServerConfig,
    initialized: bool,
}

impl McpServer {
    pub fn new(session: ModelSession, cfg: ServerConfig) -> Self {
        Self {
            session,
            cfg,
            initialized: false,
        }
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
            Err(Refusal::Rpc(code, msg, kind)) => rpc_error(
                id,
                code,
                &msg,
                Some(json_obj(vec![("code", JsonValue::String(kind.into()))])),
            ),
            Err(Refusal::Tool(v)) => rpc_result(id, tool_result(v, true)),
        })
    }

    fn dispatch(&mut self, method: &str, params: &JsonValue) -> Result<JsonValue, Refusal> {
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
            _ if !self.initialized => Err(Refusal::Rpc(
                NOT_INITIALIZED,
                "call initialize first".into(),
                "not_initialized",
            )),
            "tools/list" => Ok(tools_list()),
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
            _ => Err(Refusal::Rpc(
                METHOD_NOT_FOUND,
                format!("unknown method '{method}'"),
                "method_not_found",
            )),
        }
    }

    fn authorize(&self, tool: &str, scope: PermissionScope) -> Result<(), Refusal> {
        if self.cfg.deny.contains(tool) {
            return Err(Refusal::Rpc(
                POLICY_DENIED,
                format!("tool '{tool}' is denied by --deny"),
                "policy_denied",
            ));
        }
        if !self.cfg.scopes.contains(&scope) {
            return Err(Refusal::Rpc(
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

    fn out_root(&self) -> Result<PathBuf, Refusal> {
        self.cfg.out_root.clone().ok_or_else(|| {
            Refusal::Rpc(
                POLICY_DENIED,
                "no export root granted (start with --out <dir>)".into(),
                "policy_denied",
            )
        })
    }

    /// Runs one tool by name with JSON arguments (also used by tests and the CLI).
    fn call_tool(&mut self, name: &str, args: &JsonValue) -> Result<JsonValue, Refusal> {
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
                let opts = EvalOptions {
                    strict: a.bool("strict")?.unwrap_or(true),
                    full: a.full()?,
                    expected_rev: a.u64("expected_rev")?,
                };
                if a.bool("preview")? == Some(true) || a.bool("check_interference")? == Some(true) {
                    let e = ModelError::new(
                        ErrorCode::Unsupported,
                        "preview and check_interference are not available in this build",
                    )
                    .with_hint("omit them or set them to false");
                    return Err(tool_err(&e, true));
                }
                let targets = self.parse_fused_exports(a.map.get("out"))?;
                let mut diff = self
                    .session
                    .eval(code, &opts)
                    .map_err(|e| tool_err(&e, true))?;
                if !targets.is_empty() {
                    let (records, failed) = self.run_fused_exports(&targets);
                    if let JsonValue::Object(m) = &mut diff {
                        m.insert("exports".into(), JsonValue::Array(records));
                    }
                    if failed {
                        // The eval stays committed (`ok` and `rev` describe it); `isError`
                        // flags that at least one `exports` entry is an error record.
                        return Err(Refusal::Tool(diff));
                    }
                }
                Ok(diff)
            }
            "inspect" => {
                self.authorize(name, PermissionScope::ReadOnly)?;
                let a = Args::new(args, &["what", "part", "topic", "detail", "selector"])?;
                let req = InspectRequest {
                    what: a.str("what")?.map(str::to_string),
                    part: a.str("part")?.map(str::to_string),
                    topic: a.str("topic")?.map(str::to_string),
                    selector: a.str("selector")?.map(str::to_string),
                    full: a.full()?,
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
                let root = self.out_root()?;
                let a = Args::new(args, &["part", "format", "name", "step_schema", "views"])?;
                let part = a
                    .str("part")?
                    .ok_or_else(|| invalid("export needs `part`"))?;
                let fmt = a
                    .str("format")?
                    .ok_or_else(|| invalid("export needs `format`"))?;
                let format = ExportFormat::parse(fmt).map_err(|e| tool_err(&e, false))?;
                let schema =
                    parse_step_schema(a.str("step_schema")?).map_err(|e| tool_err(&e, false))?;
                export_to(&self.session, &root, part, format, a.str("name")?, schema)
                    .map(|r| r.to_json())
                    .map_err(|e| tool_err(&e, false))
            }
            other => Err(invalid(format!(
                "unknown tool '{other}' (eval, inspect, tx, export)"
            ))),
        }
    }

    fn parse_fused_exports(
        &self,
        out: Option<&JsonValue>,
    ) -> Result<Vec<(String, ExportFormat, Option<String>)>, Refusal> {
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
        let root = self.out_root()?;
        // The root must exist and be a directory before anything commits.
        match std::fs::canonicalize(&root) {
            Ok(r) if r.is_dir() => {}
            Ok(r) => {
                let e = ModelError::new(
                    ErrorCode::PathRejected,
                    format!("export root {} is not a directory", r.display()),
                )
                .with_hint("restart the server with --out pointing at a directory");
                return Err(tool_err(&e, false));
            }
            Err(err) => {
                let e = ModelError::new(
                    ErrorCode::PathRejected,
                    format!("export root {} is unusable: {err}", root.display()),
                )
                .with_hint("create the directory or restart the server with a valid --out");
                return Err(tool_err(&e, false));
            }
        }
        let mut out = Vec::with_capacity(items.len());
        for it in items {
            let a = Args::new(it, &["part", "format", "name"])?;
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
            let label = self.session.part(part).and_then(|p| p.label.clone());
            let effective = stem.or(label.as_deref()).unwrap_or(part);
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
            out.push((part.to_string(), format, stem.map(str::to_string)));
        }
        Ok(out)
    }

    /// Runs the exports after a committed eval; returns the records and whether any failed.
    fn run_fused_exports(
        &self,
        targets: &[(String, ExportFormat, Option<String>)],
    ) -> (Vec<JsonValue>, bool) {
        let Some(root) = self.cfg.out_root.as_deref() else {
            return (Vec::new(), true);
        };
        let mut failed = false;
        let records = targets
            .iter()
            .map(|(part, format, stem)| {
                let schema = brep_kernel::occt_native::StepWriteSchema::Ap214Is;
                match export_to(&self.session, root, part, *format, stem.as_deref(), schema) {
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
