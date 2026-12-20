//! Opt-in bridge from the studio to the agent modeling surface (`agent_model`).
//!
//! The bridge owns one [`ModelSession`] (wrapped in the `agent_model` MCP server so the tool
//! semantics are identical to `forge-model serve --mcp`) and exposes it two ways:
//! - as the namespaced agent tools `model.eval`, `model.inspect`, `model.tx` and `model.export`,
//!   which `agent_stdio` serves only when started with `--model-tools` and only after its own
//!   policy gate (known tool -> not denied -> scope -> budget) has passed;
//! - as read-only snapshots for a Model/CAD panel ([`AgentModelBridge::panel_snapshot`]) and an
//!   explicit mesh handoff for a viewport ([`AgentModelBridge::viewport_mesh`]).
//!
//! It never touches `model_agent`'s sculpt `ModelScene`: moving a mesh part into the sculpt model
//! is an explicit export/import step chosen by the caller. Staleness mirrors `model_agent`:
//! `model.eval` and `model.tx` accept `expected_rev` and refuse with a structured `stale` error,
//! without changing anything, when the session has moved on.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, PermissionScope};
use agent_model::{
    KernelTag, McpServer, ModelError, ModelSession, ServerConfig, SessionConfig, ToolError,
};
use mesh_kernel::halfedge::Mesh;

pub const TOOL_EVAL: &str = "model.eval";
pub const TOOL_INSPECT: &str = "model.inspect";
pub const TOOL_TX: &str = "model.tx";
pub const TOOL_EXPORT: &str = "model.export";
/// Subdirectory of the studio `--out` root that model exports are written into.
pub const OUT_SUBDIR: &str = "agent-model";

const PREFIX: &str = "model.";

/// Whether `name` is one of the four bridged tools.
pub fn is_model_tool(name: &str) -> bool {
    matches!(name, TOOL_EVAL | TOOL_INSPECT | TOOL_TX | TOOL_EXPORT)
}

/// `(namespaced name, description, inputSchema)` for the four bridged tools.
pub fn tool_specs() -> Vec<(String, String, JsonValue)> {
    agent_model::mcp::tool_specs()
        .into_iter()
        .map(|(name, desc, schema)| {
            (
                format!("{PREFIX}{name}"),
                format!("{desc} Scope: {}.", scope_note(name)),
                schema,
            )
        })
        .collect()
}

fn scope_note(tool: &str) -> &'static str {
    match tool {
        "inspect" => "read_only",
        "tx" => "read_only for status, scene_mutate otherwise",
        _ => "scene_mutate",
    }
}

/// One part row for a Model/CAD panel.
#[derive(Debug, Clone, PartialEq)]
pub struct PartRow {
    pub name: String,
    pub kernel: KernelTag,
    /// `occt`, `faceted` or `mesh`.
    pub backend: &'static str,
    pub bbox_min: [f64; 3],
    pub bbox_max: [f64; 3],
    pub volume_mm3: f64,
    pub faces: u64,
    pub valid: bool,
    pub closed: bool,
    /// Operation lineage (most recent last).
    pub features: Vec<String>,
}

/// Read-only view of the session for a Model/CAD panel.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelSnapshot {
    pub rev: u64,
    pub parts: Vec<PartRow>,
    /// Committed DSL sources with the revision each produced (oldest first).
    pub history: Vec<(u64, String)>,
    pub undo: usize,
    pub redo: usize,
}

/// The studio-side owner of one agent modeling session.
pub struct AgentModelBridge {
    server: McpServer,
    out_root: Option<PathBuf>,
}

impl AgentModelBridge {
    /// A bridge whose tool calls may use `scopes`; exports land in `<out>/agent-model/`.
    pub fn new(scopes: BTreeSet<PermissionScope>, out: Option<&Path>) -> Self {
        Self::with_session(ModelSession::new(SessionConfig::default()), scopes, out)
    }

    /// A bridge around an existing session.
    pub fn with_session(
        session: ModelSession,
        scopes: BTreeSet<PermissionScope>,
        out: Option<&Path>,
    ) -> Self {
        let out_root = out.map(|o| o.join(OUT_SUBDIR));
        let cfg = ServerConfig {
            scopes,
            deny: BTreeSet::new(),
            out_root: out_root.clone(),
        };
        Self {
            server: McpServer::new(session, cfg),
            out_root,
        }
    }

    pub fn session(&self) -> &ModelSession {
        self.server.session()
    }

    pub fn rev(&self) -> u64 {
        self.session().rev()
    }

    /// The scope the studio gate must check for a bridged call (`None`: unknown tool or op).
    pub fn required_scope(name: &str, args: &JsonValue) -> Option<PermissionScope> {
        McpServer::required_scope(name.strip_prefix(PREFIX)?, args)
    }

    /// Runs a bridged tool. Call only after the studio policy gate has passed.
    pub fn call(&mut self, name: &str, args: &JsonValue) -> Result<JsonValue, ToolError> {
        let tool = name.strip_prefix(PREFIX).filter(|_| is_model_tool(name));
        let Some(tool) = tool else {
            return Err(ToolError::Rpc(
                agent_api::mcp::METHOD_NOT_FOUND,
                format!("unknown tool '{name}'"),
                "method_not_found",
            ));
        };
        if self.writes(tool, args)
            && let Some(root) = &self.out_root
        {
            // The studio root itself must already be usable; only our subdirectory is created.
            let parent_ok = root.parent().is_some_and(Path::is_dir);
            if parent_ok {
                std::fs::create_dir_all(root).map_err(|e| {
                    ToolError::Tool(
                        agent_model::ModelError::new(
                            agent_model::ErrorCode::ExportError,
                            format!("cannot create {}: {e}", root.display()),
                        )
                        .to_json(false),
                    )
                })?;
            }
        }
        self.server.call_tool(tool, args)
    }

    /// Whether a call may write files (export, or eval with `preview` / `out`).
    fn writes(&self, tool: &str, args: &JsonValue) -> bool {
        match tool {
            "export" => true,
            "eval" => {
                args.get("preview").and_then(JsonValue::as_bool) == Some(true)
                    || args
                        .get("out")
                        .and_then(JsonValue::as_array)
                        .is_some_and(|a| !a.is_empty())
            }
            _ => false,
        }
    }

    /// Parts, history and undo depth for a Model/CAD panel.
    pub fn panel_snapshot(&self) -> PanelSnapshot {
        let s = self.session();
        let parts = s
            .part_names()
            .into_iter()
            .filter_map(|name| {
                let p = s.part(&name)?;
                let m = &p.summary;
                Some(PartRow {
                    kernel: p.body.kernel(),
                    backend: p.body.engine().backend_name(),
                    bbox_min: m.bbox_min,
                    bbox_max: m.bbox_max,
                    volume_mm3: m.volume_mm3,
                    faces: m.faces,
                    valid: m.valid,
                    closed: m.closed,
                    features: p.features.clone(),
                    name,
                })
            })
            .collect();
        PanelSnapshot {
            rev: s.rev(),
            parts,
            history: s
                .state()
                .log
                .iter()
                .map(|e| (e.rev, e.source.clone()))
                .collect(),
            undo: s.undo_depth(),
            redo: s.redo_depth(),
        }
    }

    /// The panel snapshot as JSON (`{rev, parts:[...], history:[...], undo, redo}`).
    pub fn panel_json(&self) -> JsonValue {
        let snap = self.panel_snapshot();
        let num = |v: f64| JsonValue::Float((v * 1000.0).round() / 1000.0);
        let parts = snap
            .parts
            .iter()
            .map(|p| {
                json_obj(vec![
                    ("name", JsonValue::String(p.name.clone())),
                    ("kernel", JsonValue::String(p.kernel.as_str().into())),
                    ("backend", JsonValue::String(p.backend.into())),
                    (
                        "bbox_mm",
                        JsonValue::Array(vec![
                            JsonValue::Array(p.bbox_min.iter().map(|c| num(*c)).collect()),
                            JsonValue::Array(p.bbox_max.iter().map(|c| num(*c)).collect()),
                        ]),
                    ),
                    ("volume_mm3", num(p.volume_mm3)),
                    ("faces", JsonValue::Int(p.faces as i64)),
                    ("valid", JsonValue::Bool(p.valid && p.closed)),
                ])
            })
            .collect();
        let history = snap
            .history
            .iter()
            .map(|(rev, code)| {
                json_obj(vec![
                    ("rev", JsonValue::Int(*rev as i64)),
                    ("code", JsonValue::String(code.clone())),
                ])
            })
            .collect();
        json_obj(vec![
            ("rev", JsonValue::Int(snap.rev as i64)),
            ("parts", JsonValue::Array(parts)),
            ("history", JsonValue::Array(history)),
            ("undo", JsonValue::Int(snap.undo as i64)),
            ("redo", JsonValue::Int(snap.redo as i64)),
        ])
    }

    /// Explicit, opt-in viewport handoff: a triangle mesh copy of `part` (OCCT parts are
    /// tessellated at the export deflection). The session and any studio scene are unchanged.
    pub fn viewport_mesh(&self, part: &str) -> Result<Mesh, ModelError> {
        let p = self.session().part(part).ok_or_else(|| {
            ModelError::new(
                agent_model::ErrorCode::UnknownName,
                format!("unknown part `{part}`"),
            )
            .with_hint(format!("parts: {}", self.session().part_names().join(", ")))
        })?;
        let body = p
            .body
            .to_mesh(agent_model::kernel::occt::LIN_DEFLECTION_MM)?;
        body.mesh().cloned().ok_or_else(|| {
            ModelError::new(
                agent_model::ErrorCode::KernelError,
                "mesh conversion returned no triangles",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_api::parse_json;

    fn all_scopes() -> BTreeSet<PermissionScope> {
        BTreeSet::from([PermissionScope::ReadOnly, PermissionScope::SceneMutate])
    }

    fn args(text: &str) -> JsonValue {
        parse_json(text).unwrap()
    }

    #[test]
    fn specs_are_namespaced_and_scoped() {
        let names: Vec<String> = tool_specs().into_iter().map(|(n, _, _)| n).collect();
        assert_eq!(names, [TOOL_EVAL, TOOL_INSPECT, TOOL_TX, TOOL_EXPORT]);
        assert!(is_model_tool("model.eval") && !is_model_tool("eval"));
        let scope = |n: &str, a: &str| AgentModelBridge::required_scope(n, &args(a));
        assert_eq!(scope(TOOL_INSPECT, "{}"), Some(PermissionScope::ReadOnly));
        assert_eq!(
            scope(TOOL_TX, r#"{"op":"status"}"#),
            Some(PermissionScope::ReadOnly)
        );
        assert_eq!(
            scope(TOOL_TX, r#"{"op":"undo"}"#),
            Some(PermissionScope::SceneMutate)
        );
        assert_eq!(scope(TOOL_TX, r#"{"op":"nope"}"#), None);
        assert_eq!(scope(TOOL_EVAL, "{}"), Some(PermissionScope::SceneMutate));
        assert_eq!(scope(TOOL_EXPORT, "{}"), Some(PermissionScope::SceneMutate));
        assert_eq!(scope("eval", "{}"), None);
    }

    #[test]
    fn panel_snapshot_history_and_viewport_handoff() {
        let mut b = AgentModelBridge::new(all_scopes(), None);
        b.call(
            TOOL_EVAL,
            &args(r#"{"code":"a = box(10, 20, 5)\nm = box(4,4,4,at=(20,0,0)) | to_mesh()"}"#),
        )
        .unwrap();
        let snap = b.panel_snapshot();
        assert_eq!(snap.rev, 1);
        assert_eq!(snap.undo, 1);
        let names: Vec<&str> = snap.parts.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a", "m"]);
        assert!((snap.parts[0].volume_mm3 - 1000.0).abs() < 1e-6);
        assert_eq!(snap.parts[1].kernel, KernelTag::Mesh);
        assert_eq!(snap.history.len(), 1);
        assert!(b.panel_json().get("parts").is_some());
        let m = b.viewport_mesh("a").unwrap();
        assert!(m.is_watertight() && !m.faces.is_empty());
        // The handoff is a copy: the session is unchanged.
        assert_eq!(b.rev(), 1);
        assert!(b.viewport_mesh("zz").is_err());
    }

    #[test]
    fn expected_rev_refuses_stale_eval_and_tx_without_changes() {
        let mut b = AgentModelBridge::new(all_scopes(), None);
        b.call(TOOL_EVAL, &args(r#"{"code":"a = box(1,1,1)"}"#))
            .unwrap();
        for (tool, a) in [
            (TOOL_EVAL, r#"{"code":"a = box(2,2,2)","expected_rev":0}"#),
            (TOOL_TX, r#"{"op":"undo","expected_rev":7}"#),
        ] {
            let Err(ToolError::Tool(e)) = b.call(tool, &args(a)) else {
                panic!("{tool} was not refused");
            };
            assert_eq!(e.get("stale"), Some(&JsonValue::Bool(true)), "{e:?}");
            assert_eq!(e.get("current_rev").and_then(JsonValue::as_i64), Some(1));
            assert_eq!(b.rev(), 1);
        }
        let ok = b
            .call(
                TOOL_EVAL,
                &args(r#"{"code":"a = box(2,2,2)","expected_rev":1}"#),
            )
            .unwrap();
        assert_eq!(ok.get("rev").and_then(JsonValue::as_i64), Some(2));
    }
}
