//! Wave 14-C: End-to-end agent studio journey over real `broadsword-studio --agent` stdio.
//!
//! Spawns the compiled `broadsword-studio` binary with piped stdin/stdout in an isolated
//! RAII scratch directory and drives it turn-by-turn over JSON-RPC 2.0:
//! 1. Handshake (`initialize`, `notifications/initialized`, `tools/list` surface check).
//! 2. Denied calls (default-denied `read_only` grant, ungranted `compute`/`destructive`
//!    scopes, disallowed workflow verb via `studio.run_verb`, unknown verb, path escape)
//!    verifying explicit `POLICY_DENIED` errors and zero unauthorized side effects.
//! 3. Create & edit a workspace project and live EDA board document.
//! 4. Run a live bridge (`eda_live_thermal`) and verify real artifacts and index entries.
//! 5. Export, save, reopen in a fresh `--agent` stdio process, and verify persisted state
//!    and readable on-disk artifacts.
//! 6. Exercise live `capability.invoke` providers (`cad.brep_solid_and_export` and
//!    `sim.fem_elasticity_solve`) with scoped sessions enforcing mutual scope denial.

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, parse_json, to_json_canonical};
use desktop_studio::agent_stdio::{
    NOT_INITIALIZED, POLICY_DENIED, TOOL_BUILD_LEVEL, TOOL_CAPABILITIES, TOOL_INVOKE, TOOL_PLAYTEST,
};
use desktop_studio::agent_studio_tools::{
    TOOL_OPEN_PROJECT, TOOL_RUN_VERB, TOOL_RUN_WORKFLOW, TOOL_SAVE_PROJECT,
};

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

const BOARD_LOADS: &[&str] = &[
    "J1=0.05:8",
    "U1=0.6:1.8",
    "C1=0:1.25",
    "U2=0.02:1.75:5:4",
    "R1=0.01:0.6",
    "D1=0.02:0.8",
    "@VIN_5V=0.3",
];

const EXPECTED_LIVE_EDA_FILES: &[&str] = &[
    "journey_artifacts/live/eda/board/board.json",
    "journey_artifacts/live/eda/board/drc_report.json",
    "journey_artifacts/live/eda/board/manifest.json",
    "journey_artifacts/live/eda/board/pcb_enclosure.obj",
    "journey_artifacts/live/eda/board/thermal_heatmap.png",
    "journey_artifacts/live/eda/board/thermal_hotspots.csv",
    "journey_artifacts/live/eda/board/thermal_hotspots.json",
];

/// Scratch directory removed on drop, keeping all outputs and shared scratch isolated.
struct Scratch {
    root: PathBuf,
    cwd: PathBuf,
    out: PathBuf,
    shared_scratch: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "bs-w14c-agent-journey-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create scratch");
        // Studio reports paths as the disk spells them, not by a short name.
        let root = foundation::path::canonicalize(root).expect("spell scratch");
        let cwd = root.join("cwd");
        let out = root.join("out");
        let shared_scratch = root.join("shared-scratch");
        fs::create_dir_all(&cwd).expect("create cwd");
        Self {
            root,
            cwd,
            out,
            shared_scratch,
        }
    }

    /// Returns every file and directory below `root`.
    fn entries(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("read dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    stack.push(path.clone());
                }
                found.push(path);
            }
        }
        found.sort();
        found
    }

    /// Verifies nothing was created outside `out` (other than the empty `cwd`).
    fn assert_contained_in_out(&self) {
        for path in self.entries() {
            assert!(
                path.starts_with(&self.out) || path == self.cwd,
                "unexpected file outside --out: {}",
                path.display()
            );
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn s(text: &str) -> JsonValue {
    JsonValue::String(text.into())
}

fn str_array(items: &[&str]) -> JsonValue {
    JsonValue::Array(items.iter().map(|item| s(item)).collect())
}

fn json_request(id: Option<i64>, method: &str, params: JsonValue) -> String {
    let mut fields = vec![
        ("jsonrpc", s("2.0")),
        ("method", s(method)),
        ("params", params),
    ];
    if let Some(id) = id {
        fields.push(("id", JsonValue::Int(id)));
    }
    to_json_canonical(&json_obj(fields)).expect("serialize JSON-RPC request")
}

/// Interactive turn-by-turn JSON-RPC client connected to a real `broadsword-studio --agent`
/// child process over piped stdin/stdout.
struct AgentSessionClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl AgentSessionClient {
    fn spawn(scratch: &Scratch, args: &[&str]) -> Self {
        let mut child = Command::new(STUDIO_BIN)
            .args(args)
            .current_dir(&scratch.cwd)
            .env("FORGE_SCRATCH_DIR", &scratch.shared_scratch)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn broadsword-studio --agent");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn send_notification(&mut self, method: &str, params: JsonValue) {
        let line = json_request(None, method, params);
        writeln!(self.stdin, "{line}").expect("write notification");
        self.stdin.flush().expect("flush notification");
    }

    fn request(&mut self, method: &str, params: JsonValue) -> JsonValue {
        let id = self.next_id;
        self.next_id += 1;
        let line = json_request(Some(id), method, params);
        writeln!(self.stdin, "{line}").expect("write request");
        self.stdin.flush().expect("flush request");

        let mut reply_line = String::new();
        let bytes = self
            .stdout
            .read_line(&mut reply_line)
            .expect("read response line");
        assert!(bytes > 0, "unexpected EOF waiting for reply to id={id}");
        let reply = parse_json(&reply_line).expect("parse JSON-RPC reply");
        assert_eq!(
            reply.get("jsonrpc").and_then(JsonValue::as_str),
            Some("2.0"),
            "missing jsonrpc 2.0: {reply:?}"
        );
        assert_eq!(
            reply.get("id").and_then(JsonValue::as_i64),
            Some(id),
            "reply id mismatch: {reply:?}"
        );
        reply
    }

    fn initialize(&mut self) -> JsonValue {
        let reply = self.request(
            "initialize",
            json_obj(vec![("protocolVersion", s(MCP_PROTOCOL_VERSION))]),
        );
        let result = reply
            .get("result")
            .unwrap_or_else(|| panic!("initialize failed: {reply:?}"))
            .clone();
        assert_eq!(
            result.get("protocolVersion").and_then(JsonValue::as_str),
            Some(MCP_PROTOCOL_VERSION)
        );
        assert_eq!(
            result
                .get("serverInfo")
                .and_then(|info| info.get("name"))
                .and_then(JsonValue::as_str),
            Some("broadsword-studio")
        );
        self.send_notification("notifications/initialized", json_obj(vec![]));
        result
    }

    fn tools_list(&mut self) -> Vec<JsonValue> {
        let reply = self.request("tools/list", json_obj(vec![]));
        reply
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonValue::as_array)
            .unwrap_or_else(|| panic!("tools/list failed: {reply:?}"))
            .to_vec()
    }

    fn call_tool_raw(&mut self, name: &str, arguments: JsonValue) -> JsonValue {
        self.request(
            "tools/call",
            json_obj(vec![("name", s(name)), ("arguments", arguments)]),
        )
    }

    fn call_tool_ok(&mut self, name: &str, arguments: JsonValue) -> JsonValue {
        let reply = self.call_tool_raw(name, arguments);
        let result = reply
            .get("result")
            .unwrap_or_else(|| panic!("{name} returned error: {reply:?}"));
        assert_eq!(
            result.get("isError").and_then(JsonValue::as_bool),
            Some(false),
            "{name} reported tool error: {result:?}"
        );
        result
            .get("structuredContent")
            .unwrap_or_else(|| panic!("{name} missing structuredContent: {result:?}"))
            .clone()
    }

    fn call_tool_rpc_error(&mut self, name: &str, arguments: JsonValue) -> (i64, String) {
        let reply = self.call_tool_raw(name, arguments);
        let error = reply
            .get("error")
            .unwrap_or_else(|| panic!("{name} unexpectedly succeeded: {reply:?}"));
        (
            error.get("code").and_then(JsonValue::as_i64).expect("code"),
            error
                .get("message")
                .and_then(JsonValue::as_str)
                .expect("message")
                .to_owned(),
        )
    }

    fn run_verb_ok(&mut self, verb: &str, args: &[&str]) -> JsonValue {
        self.call_tool_ok(
            TOOL_RUN_VERB,
            json_obj(vec![("verb", s(verb)), ("args", str_array(args))]),
        )
    }

    fn query(&mut self, args: &[&str]) -> String {
        let mut verb_args = vec!["query"];
        verb_args.extend(args);
        let result = self.run_verb_ok(verb_args[0], &verb_args[1..]);
        result
            .get("replies")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(JsonValue::as_str)
            .unwrap_or_else(|| panic!("query {args:?} missing reply: {result:?}"))
            .to_owned()
    }

    fn close(self) {
        drop(self.stdin);
        let output = self
            .child
            .wait_with_output()
            .expect("wait for broadsword-studio");
        assert!(
            output.status.success(),
            "broadsword-studio exited with {:?}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn assert_tools_surface_well_formed(tools: &[JsonValue]) {
    let expected: BTreeSet<&str> = [
        TOOL_CAPABILITIES,
        TOOL_BUILD_LEVEL,
        TOOL_PLAYTEST,
        TOOL_INVOKE,
        TOOL_OPEN_PROJECT,
        TOOL_SAVE_PROJECT,
        TOOL_RUN_VERB,
        TOOL_RUN_WORKFLOW,
    ]
    .into_iter()
    .collect();
    let mut seen = BTreeSet::new();
    for tool in tools {
        let name = tool
            .get("name")
            .and_then(JsonValue::as_str)
            .expect("tool name");
        let desc = tool
            .get("description")
            .and_then(JsonValue::as_str)
            .expect("tool description");
        let schema = tool
            .get("inputSchema")
            .and_then(JsonValue::as_object)
            .expect("tool inputSchema object");
        assert!(seen.insert(name), "duplicate tool name: {name}");
        assert!(!desc.trim().is_empty(), "empty description for {name}");
        assert_eq!(
            schema.get("type").and_then(JsonValue::as_str),
            Some("object"),
            "inputSchema.type must be object for {name}"
        );
    }
    assert_eq!(seen, expected, "unexpected default MCP tool surface");
}

fn read_json_file(path: &Path) -> JsonValue {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    assert!(!text.trim().is_empty(), "{} is empty", path.display());
    parse_json(&text).unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()))
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Debug, PartialEq, Eq)]
struct EdaDocFields {
    name: String,
    traces: usize,
    vias: usize,
    sha256: String,
}

fn parse_eda_doc_summary(summary: &str) -> EdaDocFields {
    assert!(
        !summary.contains("BSPCB2 none"),
        "expected loaded EDA doc, got: {summary}"
    );
    assert!(
        summary.starts_with("BSPCB2 "),
        "unexpected eda_doc summary prefix: {summary}"
    );
    let field = |key: &str| {
        let prefix = format!("{key}=");
        summary
            .split_whitespace()
            .find_map(|tok| tok.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("missing {key}= in eda_doc summary: {summary}"))
    };
    let name = field("name").to_owned();
    assert!(
        !name.is_empty(),
        "empty name= in eda_doc summary: {summary}"
    );
    let traces: usize = field("traces")
        .parse()
        .unwrap_or_else(|e| panic!("invalid traces= in eda_doc summary ({summary}): {e}"));
    let vias: usize = field("vias")
        .parse()
        .unwrap_or_else(|e| panic!("invalid vias= in eda_doc summary ({summary}): {e}"));
    let sha256 = field("sha256").to_owned();
    assert!(
        !sha256.is_empty() && sha256 != "invalid",
        "invalid sha256= in eda_doc summary: {summary}"
    );
    EdaDocFields {
        name,
        traces,
        vias,
        sha256,
    }
}

#[test]
fn agent_stdio_full_journey_over_mcp() {
    let scratch = Scratch::new("mcp");
    let out_arg = scratch.out.display().to_string();
    let pre_save_eda;

    // 1. Default-denied (fail-closed) session: no --grant flags => read_only only.
    {
        let mut client =
            AgentSessionClient::spawn(&scratch, &["--agent", "--mcp", "--out", &out_arg]);

        // Must refuse tools/list before initialize.
        let pre_init = client.request("tools/list", json_obj(vec![]));
        let pre_code = pre_init
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64);
        assert_eq!(pre_code, Some(NOT_INITIALIZED), "{pre_init:?}");

        // Handshake + tool list surface check.
        client.initialize();
        let tools = client.tools_list();
        assert_tools_surface_well_formed(&tools);

        // Denied calls on default read_only scope must all fail with POLICY_DENIED.
        let (code, msg) = client.call_tool_rpc_error(
            TOOL_RUN_VERB,
            json_obj(vec![
                ("verb", s("set_biome")),
                ("args", str_array(&["volcanic"])),
            ]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");
        assert!(msg.contains("scene_mutate"), "{msg}");

        let (code, msg) = client.call_tool_rpc_error(
            TOOL_SAVE_PROJECT,
            json_obj(vec![("path", s("unauthorized"))]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");

        let (code, msg) = client.call_tool_rpc_error(
            TOOL_RUN_VERB,
            json_obj(vec![
                ("verb", s("daw_scan_plugins")),
                ("args", str_array(&[])),
            ]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");
        assert!(msg.contains("destructive"), "{msg}");

        let (code, msg) = client.call_tool_rpc_error(
            TOOL_RUN_VERB,
            json_obj(vec![("verb", s("no_such_verb")), ("args", str_array(&[]))]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");
        assert!(msg.contains("unknown verb"), "{msg}");

        let (code, msg) = client.call_tool_rpc_error(
            TOOL_INVOKE,
            json_obj(vec![
                ("capability_id", s("sim.fem_elasticity_solve")),
                ("action", s("solve_static")),
            ]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");
        assert!(msg.contains("compute"), "{msg}");

        let caps = client.call_tool_ok(TOOL_CAPABILITIES, json_obj(vec![]));
        assert_eq!(
            caps.get("commands_used").and_then(JsonValue::as_i64),
            Some(0),
            "denied calls must consume zero budget"
        );
        let scopes = caps
            .get("granted_scopes")
            .and_then(JsonValue::as_array)
            .expect("granted_scopes");
        assert_eq!(scopes, &[s("read_only")]);
        assert!(
            !scratch.out.exists(),
            "denied calls must not create output directory"
        );

        client.close();
    }

    // 2. Scoped session: verify ungranted verbs remain denied, then create, edit,
    //    run live bridge, export artifacts, and save.
    {
        let mut client = AgentSessionClient::spawn(
            &scratch,
            &[
                "--agent",
                "--mcp",
                "--grant",
                "scene_mutate",
                "--out",
                &out_arg,
            ],
        );
        client.initialize();
        assert_tools_surface_well_formed(&client.tools_list());

        // Still denied even with scene_mutate granted.
        for (tool, args, want_substr) in [
            (
                TOOL_RUN_VERB,
                json_obj(vec![
                    ("verb", s("daw_scan_plugins")),
                    ("args", str_array(&[])),
                ]),
                "destructive",
            ),
            (
                TOOL_RUN_VERB,
                json_obj(vec![
                    ("verb", s("workflow_run")),
                    ("args", str_array(&["w.json"])),
                ]),
                "workflow",
            ),
            (
                TOOL_INVOKE,
                json_obj(vec![
                    ("capability_id", s("sim.fem_elasticity_solve")),
                    ("action", s("solve_static")),
                ]),
                "compute",
            ),
            (
                TOOL_SAVE_PROJECT,
                json_obj(vec![("path", s("../escaped"))]),
                "outside --out",
            ),
        ] {
            let (code, msg) = client.call_tool_rpc_error(tool, args);
            assert_eq!(code, POLICY_DENIED, "{tool}: {msg}");
            assert!(msg.contains(want_substr), "{tool}: {msg}");
        }
        assert!(!scratch.out.exists(), "denied calls wrote files");

        // Create & edit workspace state and prepare the live EDA board document.
        client.run_verb_ok("project_new", &[]);
        client.run_verb_ok("set_biome", &["volcanic"]);
        client.run_verb_ok("set_theme", &["daylight"]);
        assert_eq!(client.query(&["theme"]), "daylight");
        client.run_verb_ok(
            "create_asset",
            &["textures://journey.png", "texture", "journey-marker"],
        );
        assert_eq!(
            client.query(&["asset_version", "textures://journey.png"]),
            "1"
        );
        client.run_verb_ok("switch_mode", &["eda"]);
        client.run_verb_ok("eda_doc_new_reference", &[]);
        client.run_verb_ok("eda_doc_route", &[]);

        let saved = client.call_tool_ok(TOOL_SAVE_PROJECT, json_obj(vec![("path", s("journey"))]));
        assert_eq!(
            saved.get("unsaved").and_then(JsonValue::as_bool),
            Some(false)
        );
        let expected_project = scratch.out.join("journey.bssession");
        assert_eq!(
            saved
                .get("project")
                .and_then(JsonValue::as_str)
                .map(Path::new),
            Some(expected_project.as_path())
        );
        assert!(expected_project.is_file());

        // Run live bridge on the open routed board document.
        let mut live_args = vec!["board"];
        live_args.extend(BOARD_LOADS);
        let live_result = client.run_verb_ok("eda_live_thermal", &live_args);
        let live_reply = live_result
            .get("replies")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(JsonValue::as_str)
            .expect("eda_live_thermal reply");
        assert!(live_reply.contains("power_w=0.7"), "{live_reply}");
        assert!(
            live_reply.contains("files=7;dir=journey_artifacts/live/eda/board"),
            "{live_reply}"
        );

        // Export fabrication bundle + capability catalog, and verify live artifact index.
        client.run_verb_ok("eda_doc_export", &["fab"]);
        client.run_verb_ok("eda_doc_verify", &["fab"]);
        let eda_summary = client.query(&["eda_doc"]);
        pre_save_eda = parse_eda_doc_summary(&eda_summary);
        assert!(
            pre_save_eda.traces > 0,
            "expected non-zero traces= before save: {eda_summary}"
        );

        client.run_verb_ok("workflow_catalog", &["caps"]);
        assert_eq!(client.query(&["artifacts"]), "records=7;intact=7;bad=0");

        // Save in place so edits and artifact index persist.
        let final_save = client.call_tool_ok(TOOL_SAVE_PROJECT, json_obj(vec![]));
        assert_eq!(
            final_save.get("unsaved").and_then(JsonValue::as_bool),
            Some(false)
        );

        client.close();
    }

    scratch.assert_contained_in_out();

    // 3. Fresh --agent stdio session: reopen saved project and verify state & artifacts.
    {
        let mut client = AgentSessionClient::spawn(
            &scratch,
            &[
                "--agent",
                "--mcp",
                "--grant",
                "scene_mutate",
                "--out",
                &out_arg,
            ],
        );
        client.initialize();

        let opened = client.call_tool_ok(
            TOOL_OPEN_PROJECT,
            json_obj(vec![("path", s("journey.bssession"))]),
        );
        assert_eq!(
            opened.get("unsaved").and_then(JsonValue::as_bool),
            Some(false)
        );

        assert_eq!(client.query(&["biome"]), "volcanic");
        assert_eq!(client.query(&["artifacts"]), "records=7;intact=7;bad=0");

        client.run_verb_ok("switch_mode", &["eda"]);
        let reopened_eda = client.query(&["eda_doc"]);
        let reopened_fields = parse_eda_doc_summary(&reopened_eda);
        assert_eq!(
            reopened_fields, pre_save_eda,
            "reopened eda_doc mismatch: {reopened_eda}"
        );
        client.run_verb_ok("eda_doc_verify", &["fab"]);

        client.close();
    }

    // 4. Verify all produced artifacts exist on disk and are readable/valid.
    for rel in EXPECTED_LIVE_EDA_FILES {
        let path = scratch.out.join(rel);
        assert!(path.is_file(), "missing artifact {}", path.display());
        let bytes = fs::read(&path).expect("read artifact bytes");
        assert!(!bytes.is_empty(), "empty artifact {}", path.display());
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            let _ = read_json_file(&path);
        } else if path.extension().and_then(|e| e.to_str()) == Some("png") {
            assert!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "invalid PNG signature in {}",
                path.display()
            );
        }
    }

    let catalog = read_json_file(
        &scratch
            .out
            .join("journey_artifacts/catalog/caps.catalog.json"),
    );
    assert!(catalog.as_object().is_some(), "catalog must be JSON object");

    let fab_dir = scratch.out.join("fab");
    assert!(fab_dir.is_dir(), "missing fab export directory");
    let fab_files: Vec<_> = fs::read_dir(&fab_dir)
        .expect("read fab dir")
        .map(|entry| entry.expect("fab entry").path())
        .filter(|path| path.is_file())
        .collect();
    assert!(!fab_files.is_empty(), "fab export directory is empty");
    for file in fab_files {
        assert!(
            fs::metadata(&file).expect("fab metadata").len() > 0,
            "empty fab file {}",
            file.display()
        );
    }
}

#[test]
fn agent_stdio_capability_invoke_live_bridges_enforce_scopes() {
    let scratch = Scratch::new("cap-invoke");
    let out_arg = scratch.out.display().to_string();

    // Session with scene_mutate only: CAD bridge runs, FEM compute bridge is denied.
    {
        let mut client = AgentSessionClient::spawn(
            &scratch,
            &[
                "--agent",
                "--mcp",
                "--grant",
                "scene_mutate",
                "--out",
                &out_arg,
            ],
        );
        client.initialize();

        let (code, msg) = client.call_tool_rpc_error(
            TOOL_INVOKE,
            json_obj(vec![
                ("capability_id", s("sim.fem_elasticity_solve")),
                ("action", s("solve_static")),
            ]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");
        assert!(msg.contains("compute"), "{msg}");

        let response = client.call_tool_ok(
            TOOL_INVOKE,
            json_obj(vec![
                ("capability_id", s("cad.brep_solid_and_export")),
                ("action", s("build_and_export_step")),
                (
                    "params",
                    json_obj(vec![
                        ("solid_kind", s("filleted_bracket")),
                        ("length_mm", JsonValue::Float(240.0)),
                        ("fillet_r_mm", JsonValue::Float(12.0)),
                    ]),
                ),
            ]),
        );
        let report = response
            .get("payload")
            .and_then(|p| p.get("report"))
            .unwrap_or_else(|| panic!("missing payload.report: {response:?}"));
        assert_eq!(
            report.get("capability_id").and_then(JsonValue::as_str),
            Some("cad.brep_solid_and_export")
        );
        assert!(
            report
                .get("output_uri")
                .and_then(JsonValue::as_str)
                .is_some_and(|uri| uri.starts_with("cad://exports/") && uri.ends_with(".step")),
            "{report:?}"
        );
        let metrics = report.get("metrics").expect("CAD metrics");
        assert!(
            metrics
                .get("step_bytes")
                .and_then(JsonValue::as_f64)
                .is_some_and(|v| v > 0.0),
            "{metrics:?}"
        );
        assert!(
            metrics
                .get("volume_m3")
                .and_then(JsonValue::as_f64)
                .is_some_and(|v| v > 0.0),
            "{metrics:?}"
        );
        let sha = report
            .get("details")
            .and_then(|d| d.get("sha256"))
            .and_then(JsonValue::as_str)
            .expect("CAD sha256");
        assert!(is_sha256_hex(sha), "invalid sha256: {sha}");

        client.close();
    }

    // Session with compute only: FEM bridge runs, CAD scene_mutate bridge is denied.
    {
        let mut client = AgentSessionClient::spawn(
            &scratch,
            &["--agent", "--mcp", "--grant", "compute", "--out", &out_arg],
        );
        client.initialize();

        let (code, msg) = client.call_tool_rpc_error(
            TOOL_INVOKE,
            json_obj(vec![
                ("capability_id", s("cad.brep_solid_and_export")),
                ("action", s("build_and_export_step")),
            ]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");
        assert!(msg.contains("scene_mutate"), "{msg}");

        let response = client.call_tool_ok(
            TOOL_INVOKE,
            json_obj(vec![
                ("capability_id", s("sim.fem_elasticity_solve")),
                ("action", s("solve_static")),
                (
                    "params",
                    json_obj(vec![
                        ("load_kn", JsonValue::Float(12.0)),
                        ("stiffness_gpa", JsonValue::Float(200.0)),
                        ("length_m", JsonValue::Float(2.0)),
                    ]),
                ),
            ]),
        );
        let report = response
            .get("payload")
            .and_then(|p| p.get("report"))
            .unwrap_or_else(|| panic!("missing payload.report: {response:?}"));
        assert_eq!(
            report.get("capability_id").and_then(JsonValue::as_str),
            Some("sim.fem_elasticity_solve")
        );
        assert!(
            report
                .get("output_uri")
                .and_then(JsonValue::as_str)
                .is_some_and(|uri| !uri.is_empty()),
            "{report:?}"
        );
        let metrics = report.get("metrics").expect("FEM metrics");
        assert!(
            metrics
                .get("max_deflection_m")
                .and_then(JsonValue::as_f64)
                .is_some_and(|v| v > 0.0),
            "{metrics:?}"
        );
        assert!(
            metrics
                .get("tet_count")
                .and_then(JsonValue::as_f64)
                .is_some_and(|v| v > 0.0),
            "{metrics:?}"
        );
        let sha = report
            .get("details")
            .and_then(|d| d.get("sha256"))
            .and_then(JsonValue::as_str)
            .expect("FEM sha256");
        assert!(is_sha256_hex(sha), "invalid sha256: {sha}");

        client.close();
    }

    assert!(
        !scratch.out.exists(),
        "in-memory capability invokes must not write files"
    );
}
