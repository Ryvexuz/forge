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
use std::path::Path;

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, PermissionScope};
use agent_model::{
    BrepBackend, KernelTag, McpServer, ModelError, ModelSession, ServerConfig, SessionConfig,
    ToolError, TxOp,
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
            out_root,
            // `<out>/agent-model/` is created only right before a validated write, never for a
            // refused, stale or failing call, and is refused if it is a symlink.
            create_out_root: true,
        };
        Self {
            server: McpServer::new(session, cfg),
        }
    }

    pub fn session(&self) -> &ModelSession {
        self.server.session()
    }

    pub fn rev(&self) -> u64 {
        self.session().rev()
    }

    /// Describe policy and existing model state only. Resolving the concrete
    /// engine for a new part would probe OCCT and can load a native library.
    pub(crate) fn readiness(&self, allowed: impl Fn(&str, PermissionScope) -> bool) -> JsonValue {
        let permits = |name, args: &JsonValue| {
            Self::required_scope(name, args).is_some_and(|scope| allowed(name, scope))
        };
        let mut calls = Vec::new();
        let mut file_writes = false;
        for tool in [TOOL_INSPECT, TOOL_EVAL, TOOL_EXPORT] {
            if permits(tool, &json_obj(vec![])) {
                let state = if tool == TOOL_EXPORT && self.server.config().out_root.is_none() {
                    "needs_output"
                } else {
                    file_writes |= tool == TOOL_EXPORT;
                    "authorized"
                };
                calls.push((tool, JsonValue::String(state.into())));
            }
        }
        let operations: Vec<_> = [
            TxOp::Status,
            TxOp::Checkpoint,
            TxOp::Rollback,
            TxOp::Undo,
            TxOp::Redo,
            TxOp::Reset,
        ]
        .into_iter()
        .filter(|op| {
            permits(
                TOOL_TX,
                &json_obj(vec![("op", JsonValue::String(op.as_str().into()))]),
            )
        })
        .map(|op| JsonValue::String(op.as_str().into()))
        .collect();
        if !operations.is_empty() {
            calls.push((TOOL_TX, JsonValue::Array(operations)));
        }
        let mut info = vec![
            ("session", JsonValue::String("model".into())),
            ("shares_project", JsonValue::Bool(false)),
            ("calls", json_obj(calls)),
            ("file_writes", JsonValue::Bool(file_writes)),
        ];
        if permits(TOOL_INSPECT, &json_obj(vec![])) {
            let policy = match self.session().config().brep_backend {
                BrepBackend::Auto => "auto",
                BrepBackend::Occt => "occt",
                BrepBackend::Faceted => "faceted",
            };
            let state = self.session().state();
            // Existing bodies already know their concrete engine. This is a
            // tag lookup, independent of the policy for future parts.
            let engines: BTreeSet<_> = state
                .parts
                .values()
                .map(|part| part.body.engine().backend_name())
                .collect();
            info.extend([
                ("revision", JsonValue::Int(self.rev() as i64)),
                ("parts", JsonValue::Int(state.parts.len() as i64)),
                ("kernel", JsonValue::String(state.kernel.as_str().into())),
                (
                    "existing_engines",
                    JsonValue::Array(
                        engines
                            .into_iter()
                            .map(|tag| JsonValue::String(tag.into()))
                            .collect(),
                    ),
                ),
                ("brep_policy", JsonValue::String(policy.into())),
                ("occt", JsonValue::String("unknown".into())),
            ]);
        }
        json_obj(info)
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
        self.server.call_tool(tool, args)
    }

    /// Whether a bridged call may write files (`model.export`, or `model.eval` with
    /// `preview: true` / a non-empty `out`). The studio gate must also authorize
    /// [`TOOL_EXPORT`] for such calls, so `--deny model.export` covers fused writes.
    pub fn writes_files(name: &str, args: &JsonValue) -> bool {
        match name {
            TOOL_EXPORT => true,
            TOOL_EVAL => {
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

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bs-am-bridge-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn out_subdir_is_created_only_for_a_validated_write() {
        let out = scratch("lazy");
        let sub = out.join(OUT_SUBDIR);
        let mut b = AgentModelBridge::new(all_scopes(), Some(&out));
        b.call(TOOL_EVAL, &args(r#"{"code":"a = box(10,10,10)"}"#))
            .unwrap();
        assert!(!sub.exists(), "a plain eval created {}", sub.display());
        for (tool, a) in [
            (
                TOOL_EXPORT,
                r#"{"part":"a","format":"stl","name":"../evil"}"#,
            ),
            (TOOL_EXPORT, r#"{"part":"zz","format":"stl"}"#),
            (TOOL_EXPORT, r#"{"part":"a","format":"nope"}"#),
            (
                TOOL_EVAL,
                r#"{"code":"b = box(1,1,1)","expected_rev":0,"preview":true}"#,
            ),
            (
                TOOL_EVAL,
                r#"{"code":"b = box(1,1,1)","expected_rev":0,"out":[{"part":"a","format":"stl"}]}"#,
            ),
            (TOOL_EVAL, r#"{"code":"b = box(1,1,","preview":true}"#),
            (
                TOOL_EVAL,
                r#"{"code":"b = nope(1)","out":[{"part":"a","format":"stl"}]}"#,
            ),
            (
                TOOL_EVAL,
                r#"{"code":"b = box(1,1,1)","out":[{"part":"a","format":"stl","name":"../evil"}]}"#,
            ),
        ] {
            assert!(b.call(tool, &args(a)).is_err(), "{tool} {a} ran");
            assert!(!sub.exists(), "{tool} {a} created {}", sub.display());
        }
        assert_eq!(b.rev(), 1);
        assert_eq!(entries(&out), Vec::<String>::new());
        // A validated export creates the subdirectory and writes into it.
        b.call(TOOL_EXPORT, &args(r#"{"part":"a","format":"stl"}"#))
            .unwrap();
        assert_eq!(entries(&sub), ["a.stl"]);
        b.call(
            TOOL_EVAL,
            &args(r#"{"code":"b = box(1,1,1,at=(20,0,0))","preview":true}"#),
        )
        .unwrap();
        assert_eq!(entries(&sub), ["a.stl", "preview.png"]);
        let _ = std::fs::remove_dir_all(&out);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_or_non_directory_out_subdir_is_refused() {
        let out = scratch("link");
        let target = scratch("link-target");
        std::os::unix::fs::symlink(&target, out.join(OUT_SUBDIR)).unwrap();
        let mut b = AgentModelBridge::new(all_scopes(), Some(&out));
        b.call(TOOL_EVAL, &args(r#"{"code":"a = box(10,10,10)"}"#))
            .unwrap();
        let writes = [
            (TOOL_EXPORT, r#"{"part":"a","format":"stl"}"#),
            (TOOL_EVAL, r#"{"code":"b = box(1,1,1)","preview":true}"#),
            (
                TOOL_EVAL,
                r#"{"code":"b = box(1,1,1)","out":[{"part":"a","format":"stl"}]}"#,
            ),
        ];
        for (tool, a) in writes {
            let Err(ToolError::Tool(e)) = b.call(tool, &args(a)) else {
                panic!("{tool} {a} was not refused");
            };
            assert_eq!(
                e.get("code").and_then(JsonValue::as_str),
                Some("path_rejected"),
                "{e:?}"
            );
        }
        assert_eq!(entries(&target), Vec::<String>::new());
        assert_eq!(b.rev(), 1);
        // A regular file in its place is refused the same way.
        std::fs::remove_file(out.join(OUT_SUBDIR)).unwrap();
        std::fs::write(out.join(OUT_SUBDIR), b"x").unwrap();
        for (tool, a) in writes {
            assert!(b.call(tool, &args(a)).is_err(), "{tool} {a} ran");
        }
        assert_eq!(std::fs::read(out.join(OUT_SUBDIR)).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&out);
        let _ = std::fs::remove_dir_all(&target);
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
