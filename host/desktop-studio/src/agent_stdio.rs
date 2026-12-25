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
//!
//! `--model-tools` (opt-in) adds the agent modeling surface as `model.eval`, `model.inspect`,
//! `model.tx` and `model.export` ([`crate::agent_model_bridge`]). They pass the same gate:
//! `model.inspect` and `model.tx` `status` need `read_only`; `model.eval`, mutating `model.tx`
//! ops and `model.export` need `scene_mutate` and cost one command. Model files are written only
//! under `--out/agent-model/`.
//!
//! `studio.open_project`, `studio.save_project`, `studio.run_verb` and `studio.run_workflow`
//! ([`crate::agent_studio_tools`]) drive one studio session. Their scopes come from the script
//! verb registry, a verb that is not registered is denied, and a workflow is authorized step
//! by step before the first step runs. Verbs that are not read-only cost one command each.
//! The `help` verb lists only the verbs this session's grant, `--deny` and `--out` let it run.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use agent_api::mcp::{
    INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR, json_obj,
    negotiate_mcp_version, rpc_error, rpc_result,
};
use agent_api::{
    AgentOperation, AgentRequest, AgentSession, CapabilityContract, JsonValue, PermissionScope,
    PolicyBudget, parse_json,
};

use crate::agent_model_bridge::{self, AgentModelBridge};
use crate::agent_studio_tools::{self, StudioCall, StudioError, StudioTools};
use crate::capability_pipeline::CapabilityPipeline;
use crate::habit_editor::brief;
use crate::verb_registry::{PermissionScope as VerbScope, VerbSpec};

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
    /// Serve the opt-in agent modeling tools (`model.*`).
    pub model_tools: bool,
}

impl Default for AgentGrant {
    fn default() -> Self {
        Self {
            scopes: BTreeSet::from([PermissionScope::ReadOnly]),
            budget: PolicyBudget::default(),
            out_dir: None,
            model_tools: false,
        }
    }
}

pub const USAGE: &str = "Usage: broadsword-studio --agent [--mcp] [--grant <scope>[,<scope>...]] [--out <dir>] [--max-commands <n>] [--max-entities <n>] [--deny <tool-or-capability>]... [--model-tools]\nScopes: read_only (default), scene_mutate, compute, destructive. Reads JSON-RPC 2.0 lines on stdin and answers on stdout. No network listener. --model-tools adds model.eval, model.inspect, model.tx and model.export (agent modeling surface). studio.run_verb takes its scope from the script verb registry: view, edit and file verbs need scene_mutate and --out; verbs that reach networks, devices or plugins need destructive.";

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
            "--model-tools" => grant.model_tools = true,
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
    /// A bridged tool failed with a structured error payload.
    ToolJson(JsonValue),
}

impl AgentGrant {
    fn denied_name<'a>(&self, names: &[&'a str]) -> Option<&'a str> {
        names
            .iter()
            .copied()
            .find(|name| self.budget.denied_commands.contains(*name))
    }

    /// The deny-list and scope check behind every tool.
    fn permit(&self, names: &[&str], scope: PermissionScope) -> Result<(), Refusal> {
        if let Some(name) = self.denied_name(names) {
            return Err(denied(format!("'{name}' is denied by policy")));
        }
        if !self.scopes.contains(&scope) {
            return Err(denied(format!(
                "scope '{}' is not granted (start with --grant {})",
                scope.as_str(),
                scope.as_str()
            )));
        }
        Ok(())
    }

    /// Static grant and output checks. The caller also checks the current
    /// command budget before listing a verb in help.
    fn may_run(&self, spec: &VerbSpec) -> bool {
        let reachable = match spec.permission_scope {
            // A path argument is confined to --out, whatever the verb's scope.
            VerbScope::ReadOnly => {
                self.out_dir.is_some() || !agent_studio_tools::has_path_argument(spec)
            }
            // Without --out every other verb is refused. Of the verbs that run other verbs,
            // a tool reaches only `workflow_run`.
            VerbScope::RunWorkflow => self.out_dir.is_some() && spec.name == "workflow_run",
            _ => self.out_dir.is_some(),
        };
        let names = agent_studio_tools::policy_names(spec);
        reachable
            && self
                .permit(&names, agent_studio_tools::required_scope(spec))
                .is_ok()
    }
}

fn denied(message: impl Into<String>) -> Refusal {
    Refusal::Rpc(POLICY_DENIED, message.into(), "policy_denied")
}

fn invalid(message: impl Into<String>) -> Refusal {
    Refusal::Rpc(INVALID_PARAMS, message.into(), "invalid_params")
}

impl From<StudioError> for Refusal {
    fn from(error: StudioError) -> Self {
        match error {
            StudioError::Invalid(message) => invalid(message),
            StudioError::Denied(message) => denied(message),
            StudioError::Failed(message) => Self::Tool(message),
        }
    }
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
    model: Option<AgentModelBridge>,
    studio: StudioTools,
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
        let model = grant
            .model_tools
            .then(|| AgentModelBridge::new(grant.scopes.clone(), grant.out_dir.as_deref()));
        let studio = StudioTools::new(grant.out_dir.as_deref());
        Self {
            grant,
            mcp,
            initialized: false,
            commands_used: 0,
            pipeline: CapabilityPipeline::new(),
            session,
            model,
            studio,
        }
    }

    /// The agent modeling bridge, when started with `--model-tools`.
    pub fn model_bridge(&self) -> Option<&AgentModelBridge> {
        self.model.as_ref()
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
            Err(Refusal::ToolJson(detail)) => {
                let message = detail
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("tool failed")
                    .to_string();
                rpc_error(
                    id,
                    INTERNAL_ERROR,
                    &message,
                    Some(json_obj(vec![
                        ("code", JsonValue::String("tool_failed".into())),
                        ("detail", detail),
                    ])),
                )
            }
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
                    Err(Refusal::ToolJson(detail)) => Ok(tool_result(detail, true)),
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
        let mut tools: Vec<JsonValue> = tool_specs()
            .into_iter()
            .chain(agent_studio_tools::tool_specs())
            .map(|(name, description, schema)| {
                json_obj(vec![
                    ("name", JsonValue::String(name.into())),
                    ("description", JsonValue::String(description.into())),
                    ("inputSchema", schema),
                ])
            })
            .collect();
        if self.model.is_some() {
            tools.extend(agent_model_bridge::tool_specs().into_iter().map(
                |(name, description, schema)| {
                    json_obj(vec![
                        ("name", JsonValue::String(name)),
                        ("description", JsonValue::String(description)),
                        ("inputSchema", schema),
                    ])
                },
            ));
        }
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
        self.grant.permit(names, scope)?;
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
            studio if agent_studio_tools::is_studio_tool(studio) => {
                self.call_studio_tool(studio, args)
            }
            model if self.model.is_some() && agent_model_bridge::is_model_tool(model) => {
                self.call_model_tool(model, args)
            }
            other => Err(Refusal::Rpc(
                METHOD_NOT_FOUND,
                format!("unknown tool '{other}'"),
                "method_not_found",
            )),
        }
    }

    /// The scope and deny-list check for one registered verb.
    fn authorize_verb(&self, tool: &str, spec: &VerbSpec, cost: usize) -> Result<(), Refusal> {
        let mut names = vec![tool];
        names.extend(agent_studio_tools::policy_names(spec));
        self.authorize(&names, agent_studio_tools::required_scope(spec), cost)
    }

    /// `studio.*` project and script tools. The verb is authorized before its arguments touch
    /// the disk, and every step of a workflow before the first one runs.
    fn call_studio_tool(&mut self, name: &str, args: &JsonValue) -> Result<JsonValue, Refusal> {
        let call = StudioCall::parse(name, args)?;
        self.authorize_verb(name, call.spec(), agent_studio_tools::cost(call.spec()))?;
        let plan = self.studio.plan(call)?;
        for spec in plan.specs() {
            self.authorize_verb(name, spec, plan.cost())?;
        }
        let grant = &self.grant;
        let remaining = self.remaining();
        let (charged, result) = self.studio.run(&plan, &|spec, spent| {
            agent_studio_tools::cost(spec) <= remaining.saturating_sub(spent) && grant.may_run(spec)
        });
        self.commands_used += charged;
        Ok(result?)
    }

    /// `model.*`: the shared policy gate, then the agent modeling session. Read-only calls are
    /// free; calls that change the session or write files cost one command when they run.
    fn call_model_tool(&mut self, name: &str, args: &JsonValue) -> Result<JsonValue, Refusal> {
        if args.as_object().is_none() {
            return Err(invalid("arguments must be an object"));
        }
        let scope = AgentModelBridge::required_scope(name, args)
            .ok_or_else(|| invalid(format!("{name}: missing or unknown `op`")))?;
        let cost = usize::from(scope != PermissionScope::ReadOnly);
        self.authorize(&[name], scope, cost)?;
        if name != agent_model_bridge::TOOL_EXPORT && AgentModelBridge::writes_files(name, args) {
            // `model.eval` with `preview` / `out` writes files: `--deny model.export` covers it.
            self.authorize(
                &[agent_model_bridge::TOOL_EXPORT],
                PermissionScope::SceneMutate,
                0,
            )?;
        }
        let Some(bridge) = self.model.as_mut() else {
            return Err(Refusal::Rpc(
                METHOD_NOT_FOUND,
                format!("unknown tool '{name}'"),
                "method_not_found",
            ));
        };
        let result = bridge.call(name, args);
        // A fused export may fail after the eval committed (`ok: true`): that still ran.
        let ran = match &result {
            Ok(_) => true,
            Err(agent_model::ToolError::Tool(v)) => {
                v.get("ok").and_then(JsonValue::as_bool) == Some(true)
            }
            Err(agent_model::ToolError::Rpc(..)) => false,
        };
        if ran {
            self.commands_used += cost;
        }
        result.map_err(|e| match e {
            agent_model::ToolError::Tool(v) => Refusal::ToolJson(v),
            agent_model::ToolError::Rpc(code, message, kind) => Refusal::Rpc(code, message, kind),
        })
    }

    /// How to find script verbs, or null when `--deny` blocks the way.
    fn verb_help(&self) -> JsonValue {
        let tool = agent_studio_tools::TOOL_RUN_VERB;
        match self
            .grant
            .permit(&[tool, "help"], PermissionScope::ReadOnly)
        {
            Ok(()) => JsonValue::String(format!(
                "{tool} verb=help lists the verbs this session may run; args=[area|verb] narrows it"
            )),
            Err(_) => JsonValue::Null,
        }
    }

    /// Preserve the scope and provider inventory. Only a currently authorized
    /// invocation gets action names or parameter schemas. In particular the
    /// dispatch gate uses the capability descriptor even when one provider's
    /// contract (for example bsdb_v1) would accept a narrower grant.
    fn capability_info(&self, id: &str, scope: PermissionScope) -> JsonValue {
        let registry = self.pipeline.provider_registry();
        let names = [TOOL_INVOKE, id];
        let access = self.authorize(&names, scope, 1);
        let state = match &access {
            Err(_) if self.grant.denied_name(&names).is_some() => "denied",
            _ if !registry.has_capability(id) => "no_provider",
            Err(Refusal::Rpc(BUDGET_EXCEEDED, ..)) => "budget_exhausted",
            Err(_) => "scope_required",
            Ok(()) => "authorized",
        };
        let mut providers = Vec::new();
        let mut details = BTreeMap::new();
        for provider in registry.providers().filter(|p| p.capability_id() == id) {
            providers.push(label(provider.backend_id()));
            if access.is_ok() {
                details.insert(
                    provider.backend_id().into(),
                    provider_info(provider.contract(), scope),
                );
            }
        }
        let default = match access {
            Ok(()) => registry
                .select(id, None)
                .map_or(JsonValue::Null, |p| label(p.backend_id())),
            Err(_) => JsonValue::Null,
        };
        json_obj(vec![
            ("scope", label(scope.as_str())),
            ("providers", JsonValue::Array(providers)),
            ("state", label(state)),
            ("default_provider", default),
            ("provider_details", JsonValue::Object(details)),
        ])
    }

    fn readiness(&self) -> JsonValue {
        let allowed = |tool: &str, scope| {
            self.authorize(
                &[tool],
                scope,
                usize::from(scope != PermissionScope::ReadOnly),
            )
            .is_ok()
        };
        let output = self.grant.out_dir.is_some();
        let mut habit = Vec::new();
        for (name, scope) in [
            (TOOL_PLAYTEST, PermissionScope::ReadOnly),
            (TOOL_BUILD_LEVEL, PermissionScope::SceneMutate),
        ] {
            if allowed(name, scope) {
                habit.push((
                    name,
                    label(if output { "authorized" } else { "needs_output" }),
                ));
            }
        }
        let capability = json_obj(vec![
            ("session", label("capability")),
            ("shares_project", JsonValue::Bool(false)),
            (
                "scene_entities",
                JsonValue::Int(self.session.entities().len() as i64),
            ),
            ("output", label("session_asset_db")),
            ("cost_including_dry_run", JsonValue::Int(1)),
        ]);
        json_obj(vec![
            ("shares_gui", JsonValue::Bool(false)),
            (
                "output",
                label(if output { "configured" } else { "not_granted" }),
            ),
            ("studio", self.studio.readiness()),
            ("capability", capability),
            ("habit", json_obj(habit)),
            (
                "model",
                self.model
                    .as_ref()
                    .map_or(JsonValue::Null, |model| model.readiness(allowed)),
            ),
        ])
    }

    fn capabilities_report(&self) -> JsonValue {
        let capabilities = self
            .pipeline
            .capabilities()
            .capabilities
            .iter()
            .map(|(id, desc)| (id.clone(), self.capability_info(id, desc.permission.scope)))
            .collect::<BTreeMap<_, _>>();
        json_obj(vec![
            ("capabilities", JsonValue::Object(capabilities)),
            ("verb_help", self.verb_help()),
            ("readiness", self.readiness()),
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

fn label(s: &str) -> JsonValue {
    JsonValue::String(s.into())
}

/// Contract metadata only. The provider registry is not evidence that a native
/// library is present, or that a Studio project is the input to this backend.
fn provider_info(contract: &CapabilityContract, scope: PermissionScope) -> JsonValue {
    let backend = contract.backend_id.as_str();
    let input = match (contract.capability_id.as_str(), backend) {
        ("asset_db.query", "bsdb_v1") => "capability_assets",
        ("rendering.invoke_headless", _) => "capability_scene",
        ("code_intel.analyze" | "nodegraph.execute_wasm", _) => "parameters",
        (
            "cad.brep_solid_and_export"
            | "dcc.physics_pathtrace_export"
            | "eda.pcb_drc_and_fab"
            | "geometry.mesh_ops"
            | "numerics.compute"
            | "physics.rigid_body"
            | "physics.soft_body"
            | "sim.fem_elasticity_solve"
            | "simulation.fem",
            _,
        )
        | ("asset_db.query", "rkyv_lz4") => "example",
        _ => "unknown",
    };
    let mut sdk = Vec::new();
    if backend == "embree4" {
        sdk.push(("embree4", label("unknown")));
    }
    if contract
        .parameters
        .iter()
        .any(|p| p.spec.name == "denoise_mode")
    {
        sdk.push(("oidn_cpu", label("unknown")));
    }
    json_obj(vec![
        ("session", label("capability")),
        ("input", label(input)),
        (
            "writes_session_asset",
            JsonValue::Bool(contract.output_shape.produces_output_uri),
        ),
        ("contract_scope", label(contract.permission.scope.as_str())),
        ("effective_scope", label(scope.as_str())),
        ("maturity", label(contract.backend.maturity.as_str())),
        ("sdk", json_obj(sdk)),
        (
            "actions",
            JsonValue::Array(contract.actions.iter().map(|a| label(a)).collect()),
        ),
        (
            "parameters",
            JsonValue::Array(
                contract
                    .parameters
                    .iter()
                    .map(|p| p.to_json_value())
                    .collect(),
            ),
        ),
    ])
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
                TOOL_INVOKE,
                agent_studio_tools::TOOL_OPEN_PROJECT,
                agent_studio_tools::TOOL_SAVE_PROJECT,
                agent_studio_tools::TOOL_RUN_VERB,
                agent_studio_tools::TOOL_RUN_WORKFLOW,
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

    fn model_server(
        scopes: &[PermissionScope],
        out: Option<PathBuf>,
        mcp: bool,
    ) -> AgentStdioServer {
        let mut grant = AgentGrant {
            out_dir: out,
            model_tools: true,
            ..AgentGrant::default()
        };
        grant.scopes.extend(scopes.iter().copied());
        AgentStdioServer::new(grant, mcp)
    }

    fn call(server: &mut AgentStdioServer, id: i64, method: &str, params: &str) -> JsonValue {
        line(
            server,
            &format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#),
        )
    }

    #[test]
    fn model_tools_are_opt_in_and_listed_after_the_studio_tools() {
        let (grant, _) = parse_agent_args(&["--model-tools".to_string()]).unwrap();
        assert!(grant.model_tools);
        assert!(!AgentGrant::default().model_tools);
        let mut plain = AgentStdioServer::new(AgentGrant::default(), false);
        assert!(plain.model_bridge().is_none());
        let reply = call(&mut plain, 1, "model.inspect", "{}");
        assert_eq!(error_code(&reply), Some(METHOD_NOT_FOUND));
        let mut s = model_server(&[], None, false);
        let list = line(&mut s, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        let names: Vec<String> = list
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonValue::as_array)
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
                TOOL_INVOKE,
                agent_studio_tools::TOOL_OPEN_PROJECT,
                agent_studio_tools::TOOL_SAVE_PROJECT,
                agent_studio_tools::TOOL_RUN_VERB,
                agent_studio_tools::TOOL_RUN_WORKFLOW,
                "model.eval",
                "model.inspect",
                "model.tx",
                "model.export"
            ]
        );
    }

    #[test]
    fn model_tools_pass_the_scope_gate() {
        let mut s = model_server(&[], None, false);
        // read_only: inspect and tx status run; eval and mutating tx are refused untouched.
        let topics = call(&mut s, 1, "model.inspect", r#"{"what":"topics"}"#);
        assert!(topics.get("result").is_some(), "{topics:?}");
        let status = call(&mut s, 2, "model.tx", r#"{"op":"status"}"#);
        assert_eq!(
            status
                .get("result")
                .and_then(|r| r.get("rev"))
                .and_then(JsonValue::as_i64),
            Some(0)
        );
        for (m, p) in [
            ("model.eval", r#"{"code":"a = box(1,1,1)"}"#),
            ("model.tx", r#"{"op":"undo"}"#),
            ("model.export", r#"{"part":"a","format":"step"}"#),
        ] {
            assert_eq!(
                error_code(&call(&mut s, 3, m, p)),
                Some(POLICY_DENIED),
                "{m}"
            );
        }
        assert_eq!(
            error_code(&call(&mut s, 4, "model.tx", r#"{"op":"explode"}"#)),
            Some(INVALID_PARAMS)
        );
        assert_eq!(s.model_bridge().unwrap().rev(), 0);
        assert_eq!(s.commands_used(), 0);
    }

    #[test]
    fn model_eval_charges_the_budget_and_honours_deny_and_staleness() {
        let mut s = model_server(&[PermissionScope::SceneMutate], None, false);
        let ok = call(&mut s, 1, "model.eval", r#"{"code":"a = box(10, 10, 10)"}"#);
        assert_eq!(
            ok.get("result")
                .and_then(|r| r.get("rev"))
                .and_then(JsonValue::as_i64),
            Some(1),
            "{ok:?}"
        );
        assert_eq!(s.commands_used(), 1);
        // Read-only calls stay free.
        call(&mut s, 2, "model.inspect", r#"{"what":"part","part":"a"}"#);
        assert_eq!(s.commands_used(), 1);
        // Stale expected_rev: structured refusal, nothing changes, nothing charged.
        let stale = call(
            &mut s,
            3,
            "model.eval",
            r#"{"code":"a = box(1,1,1)","expected_rev":0}"#,
        );
        let detail = stale
            .get("error")
            .and_then(|e| e.get("data"))
            .and_then(|d| d.get("detail"));
        assert_eq!(
            detail.and_then(|d| d.get("stale")),
            Some(&JsonValue::Bool(true)),
            "{stale:?}"
        );
        assert_eq!(s.model_bridge().unwrap().rev(), 1);
        assert_eq!(s.commands_used(), 1);

        let mut grant = AgentGrant {
            model_tools: true,
            ..AgentGrant::default()
        };
        grant.scopes.insert(PermissionScope::SceneMutate);
        grant.budget.max_commands = 1;
        grant.budget.denied_commands.insert("model.tx".into());
        let mut b = AgentStdioServer::new(grant, false);
        call(&mut b, 1, "model.eval", r#"{"code":"a = box(1,1,1)"}"#);
        assert_eq!(
            error_code(&call(
                &mut b,
                2,
                "model.eval",
                r#"{"code":"b = box(1,1,1)"}"#
            )),
            Some(BUDGET_EXCEEDED)
        );
        assert_eq!(
            error_code(&call(&mut b, 3, "model.tx", r#"{"op":"status"}"#)),
            Some(POLICY_DENIED)
        );
        assert_eq!(b.model_bridge().unwrap().session().part_names(), ["a"]);
    }

    #[test]
    fn deny_model_export_also_blocks_model_eval_file_writes() {
        let out = std::env::temp_dir().join(format!("bs-agent-model-deny-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(&out).unwrap();
        let mut grant = AgentGrant {
            out_dir: Some(out.clone()),
            model_tools: true,
            ..AgentGrant::default()
        };
        grant.scopes.insert(PermissionScope::SceneMutate);
        grant
            .budget
            .denied_commands
            .insert(agent_model_bridge::TOOL_EXPORT.into());
        let mut s = AgentStdioServer::new(grant, false);
        // A plain eval (no preview, no out) still runs.
        let ok = call(&mut s, 1, "model.eval", r#"{"code":"a = box(10, 10, 10)"}"#);
        assert!(ok.get("result").is_some(), "{ok:?}");
        let empty_out = call(
            &mut s,
            2,
            "model.eval",
            r#"{"code":"c = box(1,1,1,at=(20,0,0))","out":[],"preview":false}"#,
        );
        assert!(empty_out.get("result").is_some(), "{empty_out:?}");
        for (m, p) in [
            ("model.export", r#"{"part":"a","format":"stl"}"#),
            (
                "model.eval",
                r#"{"code":"b = box(1,1,1,at=(40,0,0))","preview":true}"#,
            ),
            (
                "model.eval",
                r#"{"code":"b = box(1,1,1,at=(40,0,0))","out":[{"part":"a","format":"stl"}]}"#,
            ),
        ] {
            assert_eq!(
                error_code(&call(&mut s, 3, m, p)),
                Some(POLICY_DENIED),
                "{m} {p}"
            );
        }
        assert_eq!(s.model_bridge().unwrap().rev(), 2);
        assert_eq!(s.commands_used(), 2);
        assert!(!out.join(agent_model_bridge::OUT_SUBDIR).exists());
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn model_export_is_contained_under_out() {
        let out = std::env::temp_dir().join(format!("bs-agent-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        // Without --out the export is refused by policy.
        let mut none = model_server(&[PermissionScope::SceneMutate], None, false);
        call(
            &mut none,
            1,
            "model.eval",
            r#"{"code":"a = box(10, 10, 10)"}"#,
        );
        assert_eq!(
            error_code(&call(
                &mut none,
                2,
                "model.export",
                r#"{"part":"a","format":"stl"}"#
            )),
            Some(POLICY_DENIED)
        );
        std::fs::create_dir_all(&out).unwrap();
        let mut s = model_server(&[PermissionScope::SceneMutate], Some(out.clone()), true);
        line(
            &mut s,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        );
        let tool = |s: &mut AgentStdioServer, id: i64, name: &str, args: &str| {
            call(
                s,
                id,
                "tools/call",
                &format!(r#"{{"name":"{name}","arguments":{args}}}"#),
            )
        };
        let ev = tool(&mut s, 2, "model.eval", r#"{"code":"a = box(10, 10, 10)"}"#);
        assert_eq!(
            ev.get("result").and_then(|r| r.get("isError")),
            Some(&JsonValue::Bool(false)),
            "{ev:?}"
        );
        for (fmt, ext) in [("stl", "stl"), ("dxf", "dxf"), ("png", "png")] {
            let r = tool(
                &mut s,
                3,
                "model.export",
                &format!(r#"{{"part":"a","format":"{fmt}","name":"plate"}}"#),
            );
            let path = r
                .get("result")
                .and_then(|r| r.get("structuredContent"))
                .and_then(|c| c.get("path"))
                .and_then(JsonValue::as_str)
                .unwrap_or_else(|| panic!("{fmt}: {r:?}"))
                .to_string();
            let want = foundation::path::canonicalize(out.join(agent_model_bridge::OUT_SUBDIR))
                .unwrap()
                .join(format!("plate.{ext}"));
            assert_eq!(PathBuf::from(&path), want);
        }
        // Escapes are refused as tool errors and write nothing.
        for bad in ["../evil", "/tmp/evil", "a/b"] {
            let r = tool(
                &mut s,
                4,
                "model.export",
                &format!(r#"{{"part":"a","format":"stl","name":"{bad}"}}"#),
            );
            let res = r.get("result").unwrap();
            assert_eq!(res.get("isError"), Some(&JsonValue::Bool(true)), "{bad}");
        }
        assert!(!out.join("evil.stl").exists());
        let mut written: Vec<String> = std::fs::read_dir(out.join(agent_model_bridge::OUT_SUBDIR))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        written.sort();
        assert_eq!(written, ["plate.dxf", "plate.png", "plate.stl"]);
        assert_eq!(s.commands_used(), 4);
        let _ = std::fs::remove_dir_all(&out);
    }
}
