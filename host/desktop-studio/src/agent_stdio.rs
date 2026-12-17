//! `broadsword-studio --agent [--mcp]`: a local stdio JSON-RPC 2.0 server (Node 5.3).
//!
//! There is no network listener. One request per line on stdin, one response per line on
//! stdout. With `--mcp` the server speaks the Model Context Protocol handshake
//! (`initialize`, `tools/list`, `tools/call`); without it each tool is a JSON-RPC method.
//!
//! Every call is checked before it runs, in this order, and a rejected call has no side
//! effects: known tool → not in `--deny` → required [`PermissionScope`] granted →
//! [`PolicyBudget`] command budget. The default grant is `read_only`, so a server started
//! without `--grant` can inspect but never write (fail closed). Files are only written
//! under `--out`, into new directories named by a validated slug.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use agent_api::mcp::{
    INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, json_obj,
    negotiate_mcp_version, rpc_error, rpc_result,
};
use agent_api::{
    AgentOperation, AgentRequest, AgentSession, JsonValue, PermissionScope, PolicyBudget,
    parse_json,
};

use crate::capability_pipeline::CapabilityPipeline;
use crate::habit_editor::brief;

/// JSON-RPC server error: the call was refused by scope or deny-list policy.
pub const POLICY_DENIED: i64 = -32001;
/// JSON-RPC server error: the call would exceed the command budget.
pub const BUDGET_EXCEEDED: i64 = -32002;
/// JSON-RPC server error: MCP tools were called before `initialize`.
pub const NOT_INITIALIZED: i64 = -32003;
/// Longest accepted request line (bytes, excluding the newline).
pub const MAX_LINE_BYTES: usize = 1 << 20;

pub const TOOL_CAPABILITIES: &str = "studio.capabilities";
pub const TOOL_BUILD_LEVEL: &str = "habit.build_level";
pub const TOOL_PLAYTEST: &str = "habit.playtest_level";
pub const TOOL_INVOKE: &str = "capability.invoke";

/// What a client may do. Built from command-line flags only; requests cannot widen it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentGrant {
    pub scopes: BTreeSet<PermissionScope>,
    pub budget: PolicyBudget,
    pub out_dir: Option<PathBuf>,
}

impl Default for AgentGrant {
    fn default() -> Self {
        Self {
            scopes: BTreeSet::from([PermissionScope::ReadOnly]),
            budget: PolicyBudget::default(),
            out_dir: None,
        }
    }
}

pub const USAGE: &str = "Usage: broadsword-studio --agent [--mcp] [--grant <scope>[,<scope>...]] [--out <dir>] [--max-commands <n>] [--max-entities <n>] [--deny <tool-or-capability>]...\nScopes: read_only (default), scene_mutate, compute, destructive. Reads JSON-RPC 2.0 lines on stdin and answers on stdout. No network listener.";

/// Parses the flags that follow `--agent`. Returns the grant and whether MCP framing is on.
pub fn parse_agent_args(args: &[String]) -> Result<(AgentGrant, bool), String> {
    let mut grant = AgentGrant::default();
    let mut mcp = false;
    let mut i = 0;
    let value = |i: usize, flag: &str| -> Result<&String, String> {
        args.get(i)
            .filter(|v| !v.starts_with("--"))
            .ok_or_else(|| format!("{flag} requires a value"))
    };
    let count = |raw: &str, flag: &str| -> Result<usize, String> {
        raw.parse::<usize>()
            .map_err(|_| format!("{flag} expects a non-negative integer"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--mcp" => mcp = true,
            "--grant" => {
                i += 1;
                for scope in value(i, "--grant")?.split(',') {
                    let scope: PermissionScope = scope.parse().map_err(|e| format!("{e}"))?;
                    grant.scopes.insert(scope);
                }
            }
            "--out" => {
                i += 1;
                grant.out_dir = Some(PathBuf::from(value(i, "--out")?));
            }
            "--max-commands" => {
                i += 1;
                grant.budget.max_commands = count(value(i, "--max-commands")?, "--max-commands")?;
            }
            "--max-entities" => {
                i += 1;
                grant.budget.max_entities = count(value(i, "--max-entities")?, "--max-entities")?;
            }
            "--deny" => {
                i += 1;
                grant
                    .budget
                    .denied_commands
                    .insert(value(i, "--deny")?.clone());
            }
            other => return Err(format!("unknown --agent argument '{other}'")),
        }
        i += 1;
    }
    Ok((grant, mcp))
}

/// A refused or failed call.
enum Refusal {
    /// JSON-RPC level error (policy, budget, protocol).
    Rpc(i64, String, &'static str),
    /// The tool ran its own validation and failed without side effects.
    Tool(String),
}

fn denied(message: impl Into<String>) -> Refusal {
    Refusal::Rpc(POLICY_DENIED, message.into(), "policy_denied")
}

fn invalid(message: impl Into<String>) -> Refusal {
    Refusal::Rpc(INVALID_PARAMS, message.into(), "invalid_params")
}

fn tool_specs() -> Vec<(&'static str, &'static str, JsonValue)> {
    let string = |description: &str| {
        json_obj(vec![
            ("type", JsonValue::String("string".into())),
            ("description", JsonValue::String(description.into())),
        ])
    };
    let schema = |props: Vec<(&str, JsonValue)>, required: &[&str]| {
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
            ("additionalProperties", JsonValue::Bool(false)),
        ])
    };
    vec![
        (
            TOOL_CAPABILITIES,
            "List registered capabilities, their permission scopes, and this session's grant and remaining budget. Scope: read_only.",
            schema(vec![], &[]),
        ),
        (
            TOOL_BUILD_LEVEL,
            "Build a playable Habit level from a text brief, verify the route completes in play, and save level.bslevel + level.habit under --out/<name>. Scope: scene_mutate.",
            schema(
                vec![
                    (
                        "brief",
                        string("Level brief (see game-editor examples/brief_level/README.md)"),
                    ),
                    (
                        "name",
                        string("New directory name: lowercase letters, digits, '-' or '_' (1-48)"),
                    ),
                ],
                &["brief", "name"],
            ),
        ),
        (
            TOOL_PLAYTEST,
            "Reopen a saved level from disk, verify checksums and replay its run to completion. Scope: read_only.",
            schema(
                vec![("name", string("Level directory name under --out"))],
                &["name"],
            ),
        ),
        (
            TOOL_INVOKE,
            "Invoke a registered capability provider. Scope: the capability's declared scope.",
            schema(
                vec![
                    (
                        "capability_id",
                        string("Capability id, e.g. sim.fem_elasticity_solve"),
                    ),
                    ("backend_id", string("Optional backend id")),
                    ("action", string("Provider action")),
                    (
                        "params",
                        json_obj(vec![("type", JsonValue::String("object".into()))]),
                    ),
                    (
                        "dry_run",
                        json_obj(vec![("type", JsonValue::String("boolean".into()))]),
                    ),
                ],
                &["capability_id", "action"],
            ),
        ),
    ]
}

fn slug(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

pub struct AgentStdioServer {
    grant: AgentGrant,
    mcp: bool,
    initialized: bool,
    commands_used: usize,
    pipeline: CapabilityPipeline,
    session: AgentSession,
}

/// Skips input up to and including the next `\n` (or EOF) without buffering it: memory
/// stays bounded by the reader's own buffer however long the line is.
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

impl AgentStdioServer {
    pub fn new(grant: AgentGrant, mcp: bool) -> Self {
        let session = AgentSession::new(grant.budget.clone());
        Self {
            grant,
            mcp,
            initialized: false,
            commands_used: 0,
            pipeline: CapabilityPipeline::new(),
            session,
        }
    }

    pub fn commands_used(&self) -> usize {
        self.commands_used
    }

    /// Serve requests until end of input. Each response is flushed immediately.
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
                // Discard the rest of the oversized line before answering.
                discard_line(&mut input)?;
                Some(rpc_error(
                    JsonValue::Null,
                    INVALID_REQUEST,
                    "request line too long",
                    None,
                ))
            } else {
                match std::str::from_utf8(&raw) {
                    Ok(line) => self.handle_line(line),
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

    /// Handle one JSON-RPC line. Returns `None` for notifications and blank lines.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let request = match parse_json(line) {
            Ok(v) => v,
            Err(e) => {
                return Some(rpc_error(
                    JsonValue::Null,
                    PARSE_ERROR,
                    &format!("JSON parse error: {e}"),
                    None,
                ));
            }
        };
        let id = request.get("id").cloned();
        let reply_id = id.clone().unwrap_or(JsonValue::Null);
        if request.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
            return Some(rpc_error(
                reply_id,
                INVALID_REQUEST,
                "expected jsonrpc 2.0",
                None,
            ));
        }
        let Some(method) = request.get("method").and_then(JsonValue::as_str) else {
            return Some(rpc_error(reply_id, INVALID_REQUEST, "missing method", None));
        };
        let params = request.get("params").cloned().unwrap_or(json_obj(vec![]));
        let result = self.dispatch(method, &params);
        // Notifications never get a reply, even on error.
        let id = id?;
        Some(match result {
            Ok(value) => rpc_result(id, value),
            Err(Refusal::Rpc(code, message, kind)) => rpc_error(
                id,
                code,
                &message,
                Some(json_obj(vec![("code", JsonValue::String(kind.into()))])),
            ),
            Err(Refusal::Tool(message)) => rpc_error(
                id,
                INTERNAL_ERROR,
                &message,
                Some(json_obj(vec![(
                    "code",
                    JsonValue::String("tool_failed".into()),
                )])),
            ),
        })
    }

    fn dispatch(&mut self, method: &str, params: &JsonValue) -> Result<JsonValue, Refusal> {
        if !self.mcp {
            return match method {
                "ping" => Ok(json_obj(vec![])),
                "tools/list" => Ok(self.tools_list()),
                _ => self.call_tool(method, params),
            };
        }
        match method {
            "initialize" => {
                self.initialized = true;
                let version = params.get("protocolVersion").and_then(JsonValue::as_str);
                Ok(json_obj(vec![
                    (
                        "protocolVersion",
                        JsonValue::String(negotiate_mcp_version(version).into()),
                    ),
                    (
                        "capabilities",
                        json_obj(vec![("tools", json_obj(vec![("listChanged", JsonValue::Bool(false))]))]),
                    ),
                    (
                        "serverInfo",
                        json_obj(vec![
                            ("name", JsonValue::String("broadsword-studio".into())),
                            ("version", JsonValue::String(env!("CARGO_PKG_VERSION").into())),
                        ]),
                    ),
                    (
                        "instructions",
                        JsonValue::String(
                            "Local Broadsword Studio tools over stdio. Writes need --grant and --out."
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
            "tools/list" => Ok(self.tools_list()),
            "tools/call" => {
                let name = params
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| invalid("tools/call needs a tool name"))?
                    .to_string();
                let arguments = params.get("arguments").cloned().unwrap_or(json_obj(vec![]));
                match self.call_tool(&name, &arguments) {
                    Ok(value) => Ok(tool_result(value, false)),
                    Err(Refusal::Tool(message)) => {
                        Ok(tool_result(JsonValue::String(message), true))
                    }
                    Err(rpc) => Err(rpc),
                }
            }
            _ => Err(Refusal::Rpc(
                METHOD_NOT_FOUND,
                format!("unknown method '{method}'"),
                "method_not_found",
            )),
        }
    }

    fn tools_list(&self) -> JsonValue {
        let tools = tool_specs()
            .into_iter()
            .map(|(name, description, schema)| {
                json_obj(vec![
                    ("name", JsonValue::String(name.into())),
                    ("description", JsonValue::String(description.into())),
                    ("inputSchema", schema),
                ])
            })
            .collect();
        json_obj(vec![("tools", JsonValue::Array(tools))])
    }

    fn remaining(&self) -> usize {
        self.grant
            .budget
            .max_commands
            .saturating_sub(self.commands_used)
    }

    /// Policy gate shared by every tool. Runs before any work.
    fn authorize(
        &self,
        names: &[&str],
        scope: PermissionScope,
        cost: usize,
    ) -> Result<(), Refusal> {
        if let Some(name) = names
            .iter()
            .find(|n| self.grant.budget.denied_commands.contains(**n))
        {
            return Err(denied(format!("'{name}' is denied by policy")));
        }
        if !self.grant.scopes.contains(&scope) {
            return Err(denied(format!(
                "scope '{}' is not granted (start with --grant {})",
                scope.as_str(),
                scope.as_str()
            )));
        }
        if cost > self.remaining() {
            return Err(Refusal::Rpc(
                BUDGET_EXCEEDED,
                format!(
                    "command budget exceeded: {cost} needed, {} of {} remaining",
                    self.remaining(),
                    self.grant.budget.max_commands
                ),
                "budget_exceeded",
            ));
        }
        Ok(())
    }

    fn arg<'a>(args: &'a JsonValue, key: &str) -> Result<&'a str, Refusal> {
        args.get(key)
            .and_then(JsonValue::as_str)
            .ok_or_else(|| invalid(format!("missing string argument '{key}'")))
    }

    fn check_keys(args: &JsonValue, allowed: &[&str]) -> Result<(), Refusal> {
        let map = args
            .as_object()
            .ok_or_else(|| invalid("arguments must be an object"))?;
        match map.keys().find(|k| !allowed.contains(&k.as_str())) {
            Some(k) => Err(invalid(format!("unknown argument '{k}'"))),
            None => Ok(()),
        }
    }

    fn level_dir(&self, name: &str) -> Result<PathBuf, Refusal> {
        if !slug(name) {
            return Err(invalid("name must be 1-48 of a-z, 0-9, '-' or '_'"));
        }
        let out = self
            .grant
            .out_dir
            .as_ref()
            .ok_or_else(|| denied("no output directory granted (start with --out <dir>)"))?;
        Ok(out.join(name))
    }

    fn call_tool(&mut self, name: &str, args: &JsonValue) -> Result<JsonValue, Refusal> {
        match name {
            TOOL_CAPABILITIES => {
                Self::check_keys(args, &[])?;
                self.authorize(&[name], PermissionScope::ReadOnly, 0)?;
                Ok(self.capabilities_report())
            }
            TOOL_BUILD_LEVEL => {
                Self::check_keys(args, &["brief", "name"])?;
                let brief_text = Self::arg(args, "brief")?;
                let dir = self.level_dir(Self::arg(args, "name")?)?;
                // Scope and deny-list first; the planner then charges the real cost
                // against what is left, so an over-budget brief fails before any write.
                self.authorize(&[name], PermissionScope::SceneMutate, 0)?;
                if self.remaining() == 0 {
                    self.authorize(&[name], PermissionScope::SceneMutate, 1)?;
                }
                if std::fs::symlink_metadata(&dir).is_ok() {
                    return Err(invalid(format!("{} already exists", dir.display())));
                }
                let budget = PolicyBudget {
                    max_commands: self.remaining(),
                    ..self.grant.budget.clone()
                };
                let level =
                    brief::build_from_brief(brief_text, PermissionScope::SceneMutate, &budget)
                        .map_err(|e| {
                            if e.contains("command budget") || e.contains("entity budget") {
                                Refusal::Rpc(BUDGET_EXCEEDED, e, "budget_exceeded")
                            } else if e.contains("denied by policy") {
                                denied(e)
                            } else {
                                Refusal::Tool(e)
                            }
                        })?;
                if let Some(out) = &self.grant.out_dir {
                    std::fs::create_dir_all(out).map_err(|e| Refusal::Tool(e.to_string()))?;
                }
                brief::save_level(&level, &dir).map_err(Refusal::Tool)?;
                self.commands_used += level.commands;
                let report = brief::reload_and_playtest(&dir).map_err(Refusal::Tool)?;
                Ok(json_obj(vec![
                    ("title", JsonValue::String(level.plan.title.clone())),
                    ("dir", JsonValue::String(dir.display().to_string())),
                    (
                        "bslevel",
                        JsonValue::String(dir.join("level.bslevel").display().to_string()),
                    ),
                    ("edits", JsonValue::Int(level.plan.edits.len() as i64)),
                    ("commands", JsonValue::Int(level.commands as i64)),
                    ("pickups", ticks_json(&level.pickups)),
                    ("reloaded_pickups", ticks_json(&report.pickups)),
                    ("crystals", JsonValue::Int(report.crystals as i64)),
                    ("scene_sha256", JsonValue::String(report.scene_sha256)),
                    ("bslevel_sha256", JsonValue::String(report.bslevel_sha256)),
                    (
                        "remaining_commands",
                        JsonValue::Int(self.remaining() as i64),
                    ),
                ]))
            }
            TOOL_PLAYTEST => {
                Self::check_keys(args, &["name"])?;
                let dir = self.level_dir(Self::arg(args, "name")?)?;
                self.authorize(&[name], PermissionScope::ReadOnly, 0)?;
                let report = brief::reload_and_playtest(&dir).map_err(Refusal::Tool)?;
                Ok(json_obj(vec![
                    ("title", JsonValue::String(report.title)),
                    (
                        "completed",
                        JsonValue::Bool(report.pickups.len() == report.crystals),
                    ),
                    ("crystals", JsonValue::Int(report.crystals as i64)),
                    ("pickups", ticks_json(&report.pickups)),
                    ("ticks", JsonValue::Int(report.ticks as i64)),
                    ("scene_sha256", JsonValue::String(report.scene_sha256)),
                    ("bslevel_sha256", JsonValue::String(report.bslevel_sha256)),
                ]))
            }
            TOOL_INVOKE => {
                Self::check_keys(
                    args,
                    &["capability_id", "backend_id", "action", "params", "dry_run"],
                )?;
                let capability = Self::arg(args, "capability_id")?.to_string();
                let action = Self::arg(args, "action")?.to_string();
                let backend = match args.get("backend_id") {
                    None => None,
                    Some(v) => Some(
                        v.as_str()
                            .ok_or_else(|| invalid("backend_id must be a string"))?
                            .to_string(),
                    ),
                };
                let params: BTreeMap<String, JsonValue> = match args.get("params") {
                    None => BTreeMap::new(),
                    Some(v) => v
                        .as_object()
                        .ok_or_else(|| invalid("params must be an object"))?
                        .clone(),
                };
                let dry_run = match args.get("dry_run") {
                    None => false,
                    Some(v) => v
                        .as_bool()
                        .ok_or_else(|| invalid("dry_run must be a boolean"))?,
                };
                let scope = self
                    .pipeline
                    .capabilities()
                    .get(&capability)
                    .map(|d| d.permission.scope)
                    .ok_or_else(|| invalid(format!("unknown capability '{capability}'")))?;
                self.authorize(&[name, &capability], scope, 1)?;
                let mut request = AgentRequest::new(
                    "mcp",
                    AgentOperation::InvokeBackend {
                        capability_id: capability,
                        backend_id: backend,
                        action,
                        params,
                    },
                );
                request.dry_run = dry_run;
                let response = self
                    .pipeline
                    .execute_agent_request(&mut self.session, request);
                let text = response
                    .to_json()
                    .map_err(|e| Refusal::Tool(e.to_string()))?;
                let value = parse_json(&text).map_err(|e| Refusal::Tool(e.to_string()))?;
                if let Some(error) = &response.error {
                    return Err(Refusal::Tool(format!("{}: {}", error.code, error.message)));
                }
                self.commands_used += 1;
                Ok(value)
            }
            other => Err(Refusal::Rpc(
                METHOD_NOT_FOUND,
                format!("unknown tool '{other}'"),
                "method_not_found",
            )),
        }
    }

    fn capabilities_report(&self) -> JsonValue {
        let registry = self.pipeline.provider_registry();
        let capabilities = self
            .pipeline
            .capabilities()
            .capabilities
            .iter()
            .map(|(id, desc)| {
                let providers = registry
                    .providers()
                    .filter(|p| p.capability_id() == id)
                    .map(|p| JsonValue::String(p.backend_id().into()))
                    .collect();
                (
                    id.clone(),
                    json_obj(vec![
                        (
                            "scope",
                            JsonValue::String(desc.permission.scope.as_str().into()),
                        ),
                        ("providers", JsonValue::Array(providers)),
                    ]),
                )
            })
            .collect::<BTreeMap<_, _>>();
        json_obj(vec![
            ("capabilities", JsonValue::Object(capabilities)),
            (
                "granted_scopes",
                JsonValue::Array(
                    self.grant
                        .scopes
                        .iter()
                        .map(|s| JsonValue::String(s.as_str().into()))
                        .collect(),
                ),
            ),
            (
                "max_commands",
                JsonValue::Int(self.grant.budget.max_commands as i64),
            ),
            ("commands_used", JsonValue::Int(self.commands_used as i64)),
            (
                "remaining_commands",
                JsonValue::Int(self.remaining() as i64),
            ),
            (
                "out_dir",
                self.grant.out_dir.as_ref().map_or(JsonValue::Null, |p| {
                    JsonValue::String(p.display().to_string())
                }),
            ),
        ])
    }
}

fn ticks_json(ticks: &[usize]) -> JsonValue {
    JsonValue::Array(ticks.iter().map(|t| JsonValue::Int(*t as i64)).collect())
}

fn tool_result(value: JsonValue, is_error: bool) -> JsonValue {
    let text = agent_api::to_json_canonical(&value).unwrap_or_else(|_| "null".into());
    let mut entries = vec![
        (
            "content",
            JsonValue::Array(vec![json_obj(vec![
                ("type", JsonValue::String("text".into())),
                ("text", JsonValue::String(text)),
            ])]),
        ),
        ("isError", JsonValue::Bool(is_error)),
    ];
    if !is_error {
        entries.push(("structuredContent", value));
    }
    json_obj(entries)
}

/// Entry point for `broadsword-studio --agent ...`: serves stdin until it closes.
pub fn run_agent_stdio(args: &[String]) -> Result<(), String> {
    let (grant, mcp) = parse_agent_args(args)?;
    if let Some(out) = &grant.out_dir
        && out.exists()
        && !out.is_dir()
    {
        return Err(format!("--out {} is not a directory", out.display()));
    }
    let mut server = AgentStdioServer::new(grant, mcp);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    server
        .serve(stdin.lock(), stdout.lock())
        .map_err(|e| format!("stdio: {e}"))
}

/// Exposed for tests: the output directory a level name resolves to under `out`.
pub fn level_path(out: &Path, name: &str) -> Option<PathBuf> {
    slug(name).then(|| out.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(server: &mut AgentStdioServer, text: &str) -> JsonValue {
        parse_json(&server.handle_line(text).expect("reply")).unwrap()
    }

    fn error_code(reply: &JsonValue) -> Option<i64> {
        reply.get("error")?.get("code")?.as_i64()
    }

    #[test]
    fn flags_default_to_read_only_and_reject_unknown_input() {
        let (grant, mcp) = parse_agent_args(&[]).unwrap();
        assert!(!mcp);
        assert_eq!(grant.scopes, BTreeSet::from([PermissionScope::ReadOnly]));
        assert_eq!(grant.out_dir, None);
        let args: Vec<String> = [
            "--mcp",
            "--grant",
            "scene_mutate,compute",
            "--out",
            "x",
            "--max-commands",
            "9",
            "--deny",
            "capability.invoke",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let (grant, mcp) = parse_agent_args(&args).unwrap();
        assert!(mcp);
        assert!(grant.scopes.contains(&PermissionScope::SceneMutate));
        assert!(grant.scopes.contains(&PermissionScope::Compute));
        assert!(!grant.scopes.contains(&PermissionScope::Destructive));
        assert_eq!(grant.budget.max_commands, 9);
        assert!(grant.budget.denied_commands.contains("capability.invoke"));
        for bad in [
            &["--grant", "root"][..],
            &["--listen", "0.0.0.0:80"],
            &["--out"],
            &["--max-commands", "-1"],
        ] {
            let bad: Vec<String> = bad.iter().map(|s| s.to_string()).collect();
            assert!(parse_agent_args(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn protocol_errors_handshake_and_notifications() {
        let mut s = AgentStdioServer::new(AgentGrant::default(), true);
        assert_eq!(error_code(&line(&mut s, "{nope")), Some(PARSE_ERROR));
        assert_eq!(
            error_code(&line(&mut s, r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#)),
            Some(INVALID_REQUEST)
        );
        assert_eq!(
            error_code(&line(
                &mut s,
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#
            )),
            Some(NOT_INITIALIZED)
        );
        let init = line(
            &mut s,
            r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        );
        assert_eq!(
            init.get("result")
                .unwrap()
                .get("protocolVersion")
                .unwrap()
                .as_str(),
            Some("2025-06-18")
        );
        assert!(
            s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
        let tools = line(&mut s, r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#);
        let names: Vec<_> = tools
            .get("result")
            .unwrap()
            .get("tools")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.get("name").unwrap().as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            names,
            [
                TOOL_CAPABILITIES,
                TOOL_BUILD_LEVEL,
                TOOL_PLAYTEST,
                TOOL_INVOKE
            ]
        );
        assert_eq!(
            error_code(&line(
                &mut s,
                r#"{"jsonrpc":"2.0","id":5,"method":"resources/list"}"#
            )),
            Some(METHOD_NOT_FOUND)
        );
    }

    #[test]
    fn writes_and_compute_fail_closed_without_a_grant() {
        let out = std::env::temp_dir().join(format!("bs-agent-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let grant = AgentGrant {
            out_dir: Some(out.clone()),
            ..AgentGrant::default()
        };
        let mut s = AgentStdioServer::new(grant, false);
        let build = r#"{"jsonrpc":"2.0","id":1,"method":"habit.build_level","params":{"name":"a","brief":"Create A\nStart at 0 10\nPlace crystal C at 0 4\nPlay forward for 200 ticks"}}"#;
        assert_eq!(error_code(&line(&mut s, build)), Some(POLICY_DENIED));
        let invoke = r#"{"jsonrpc":"2.0","id":2,"method":"capability.invoke","params":{"capability_id":"sim.fem_elasticity_solve","action":"solve_static"}}"#;
        assert_eq!(error_code(&line(&mut s, invoke)), Some(POLICY_DENIED));
        assert_eq!(s.commands_used(), 0);
        assert_eq!(s.session.doc.db.asset_count(), 0);
        assert!(!out.exists(), "a refused call created the output directory");
        let caps = line(
            &mut s,
            r#"{"jsonrpc":"2.0","id":3,"method":"studio.capabilities"}"#,
        );
        let caps = caps.get("result").unwrap().get("capabilities").unwrap();
        for id in [
            "cad.brep_solid_and_export",
            "dcc.physics_pathtrace_export",
            "eda.pcb_drc_and_fab",
            "sim.fem_elasticity_solve",
        ] {
            assert_eq!(
                caps.get(id)
                    .unwrap()
                    .get("providers")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .len(),
                1,
                "{id}"
            );
        }
        assert!(level_path(&out, "../escape").is_none());
        assert!(level_path(&out, "Upper").is_none());
    }

    /// Yields `len` bytes of `x` without allocating them, so the test line is far larger
    /// than anything the server may buffer.
    struct Filler {
        left: u64,
    }

    impl std::io::Read for Filler {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf
                .len()
                .min(usize::try_from(self.left).unwrap_or(usize::MAX));
            buf[..n].fill(b'x');
            self.left -= n as u64;
            Ok(n)
        }
    }

    #[test]
    fn oversized_line_is_discarded_and_the_next_request_is_served() {
        let tail = "\n{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n";
        let huge = Filler {
            left: 64 * MAX_LINE_BYTES as u64,
        };
        let input = std::io::BufReader::with_capacity(8192, huge.chain(tail.as_bytes()));
        let mut out = Vec::new();
        let mut s = AgentStdioServer::new(AgentGrant::default(), false);
        s.serve(input, &mut out).unwrap();
        let replies: Vec<JsonValue> = std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|l| parse_json(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 2, "{replies:?}");
        assert_eq!(error_code(&replies[0]), Some(INVALID_REQUEST));
        assert_eq!(replies[1].get("id").and_then(JsonValue::as_i64), Some(7));
        assert!(replies[1].get("result").is_some(), "{:?}", replies[1]);

        // An over-limit line cut off by EOF is answered once and ends the session.
        let mut out = Vec::new();
        let cut = Filler {
            left: MAX_LINE_BYTES as u64 + 10,
        };
        s.serve(std::io::BufReader::new(cut), &mut out).unwrap();
        assert_eq!(std::str::from_utf8(&out).unwrap().lines().count(), 1);
    }

    #[test]
    fn entity_budget_exhaustion_is_budget_exceeded_with_no_writes() {
        let out = std::env::temp_dir().join(format!("bs-agent-entities-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let mut grant = AgentGrant {
            out_dir: Some(out.clone()),
            ..AgentGrant::default()
        };
        grant.scopes.insert(PermissionScope::SceneMutate);
        grant.budget.max_entities = 1;
        let mut s = AgentStdioServer::new(grant, false);
        let build = r#"{"jsonrpc":"2.0","id":1,"method":"habit.build_level","params":{"name":"a","brief":"Create A\nStart at 0 10\nPlace crystal C at 0 4\nPlace crystal D at 0 -4\nPlace prop T at 4 4\nPlay forward for 200 ticks"}}"#;
        let reply = line(&mut s, build);
        assert_eq!(error_code(&reply), Some(BUDGET_EXCEEDED), "{reply:?}");
        assert_eq!(s.commands_used(), 0);
        assert!(!out.exists(), "a refused call created the output directory");
    }
}
