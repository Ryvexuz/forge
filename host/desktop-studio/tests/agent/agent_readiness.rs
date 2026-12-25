//! Readiness is a description of the current transport, independent of the GUI.
//! Drive the public stdio server exactly as a client would.
use crate::scratch;

use agent_api::{JsonValue as J, PermissionScope, mcp::json_obj, parse_json, to_json_canonical};
use desktop_studio::{
    agent_stdio::{
        AgentGrant, AgentStdioServer, BUDGET_EXCEEDED, POLICY_DENIED, TOOL_CAPABILITIES,
        TOOL_INVOKE,
    },
    agent_studio_tools::{TOOL_RUN_VERB, TOOL_RUN_WORKFLOW, TOOL_SAVE_PROJECT},
};
use std::{fs, path::PathBuf};

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "agent readiness",
        ))
    }
    fn grant(&self) -> AgentGrant {
        let mut grant = AgentGrant {
            out_dir: Some(self.0.join("out")),
            ..AgentGrant::default()
        };
        grant
            .scopes
            .extend([PermissionScope::SceneMutate, PermissionScope::Compute]);
        grant
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn s(v: &str) -> J {
    J::String(v.into())
}

fn at<'a>(v: &'a J, keys: &[&str]) -> &'a J {
    keys.iter().fold(v, |node, key| {
        node.get(key)
            .unwrap_or_else(|| panic!("missing {key} in {keys:?}"))
    })
}

fn rpc(server: &mut AgentStdioServer, method: &str, params: J) -> Result<J, J> {
    let req = json_obj(vec![
        ("jsonrpc", s("2.0")),
        ("id", J::Int(1)),
        ("method", s(method)),
        ("params", params),
    ]);
    let line = server
        .handle_line(&to_json_canonical(&req).unwrap())
        .unwrap();
    let reply = parse_json(&line).unwrap();
    assert_eq!(reply.get("id"), Some(&J::Int(1)));
    match reply.get("result") {
        Some(v) => Ok(v.clone()),
        None => Err(at(&reply, &["error"]).clone()),
    }
}

fn report(server: &mut AgentStdioServer) -> J {
    rpc(server, TOOL_CAPABILITIES, json_obj(vec![])).unwrap()
}

fn help(server: &mut AgentStdioServer, topic: &str) -> Result<String, J> {
    let args = json_obj(vec![
        ("verb", s("help")),
        ("args", J::Array(vec![s(topic)])),
    ]);
    let result = rpc(server, TOOL_RUN_VERB, args)?;
    Ok(at(&result, &["replies"]).as_array().unwrap()[0]
        .as_str()
        .unwrap()
        .to_owned())
}

fn count(server: &mut AgentStdioServer) -> Result<J, J> {
    rpc(
        server,
        TOOL_INVOKE,
        json_obj(vec![
            ("capability_id", s("asset_db.query")),
            ("backend_id", s("bsdb_v1")),
            ("action", s("count_assets")),
        ]),
    )
}

#[test]
fn discovery_stays_lazy_and_distinguishes_a_real_project_from_an_example() {
    let root = Root::new();
    let mut server = AgentStdioServer::new(root.grant(), false);
    let before = report(&mut server);
    let step = help(&mut server, "cad_part_export_step").unwrap();
    assert!(
        step.contains("scene_mutate")
            && step.contains("no open CAD part")
            && step.contains("OCCT availability unknown"),
        "{step}"
    );
    assert!(
        help(&mut server, "project_save")
            .unwrap()
            .contains("needs a saved project")
    );
    assert!(help(&mut server, "run_studio").unwrap().contains("example"));
    assert_eq!(before, report(&mut server));
    let doc = ["readiness", "studio", "document"];
    assert_eq!(at(&before, &doc), &s("not_initialized"));
    assert_eq!(at(&before, &["readiness", "shares_gui"]), &J::Bool(false));
    assert_eq!(
        at(&before, &["readiness", "studio", "backend"]),
        &s("cpu_preview")
    );
    assert_eq!(at(&before, &["readiness", "model"]), &J::Null);
    assert_eq!(
        at(&before, &["readiness", "capability", "shares_project"]),
        &J::Bool(false)
    );
    let cad = at(
        &before,
        &[
            "capabilities",
            "cad.brep_solid_and_export",
            "provider_details",
            "brep_kernel",
        ],
    );
    assert_eq!(cad.get("input"), Some(&s("example")));
    assert_eq!(cad.get("session"), Some(&s("capability")));
    assert!(!root.0.join("out").exists());
    assert_eq!(server.commands_used(), 0);

    rpc(
        &mut server,
        TOOL_RUN_VERB,
        json_obj(vec![
            ("verb", s("query")),
            ("args", J::Array(vec![s("project")])),
        ]),
    )
    .unwrap();
    assert_eq!(at(&report(&mut server), &doc), &s("untitled"));
    rpc(
        &mut server,
        TOOL_SAVE_PROJECT,
        json_obj(vec![("path", s("mine"))]),
    )
    .unwrap();
    assert!(root.0.join("out/mine.bssession").is_file());
    assert_eq!(at(&report(&mut server), &doc), &s("open"));
    assert!(
        !help(&mut server, "project_save")
            .unwrap()
            .contains("needs a saved project")
    );
    assert_eq!(server.commands_used(), 1);
}

#[test]
fn a_help_only_workflow_does_not_start_a_studio_session() {
    let root = Root::new();
    let mut server = AgentStdioServer::new(root.grant(), false);
    fs::create_dir(root.0.join("out")).unwrap();
    let manifest = |produces: &str| {
        let workflow = r#"{
          "schema":"forge.workflow.v1", "name":"discovery",
          "steps":[{"id":"read","studio":"dcc","verb":"help","args":["cad_dimensions"],
            "depends_on":[],"produces":[]}]
        }"#
        .replace(r#""produces":[]"#, &format!(r#""produces":{produces}"#));
        fs::write(root.0.join("out/help.json"), workflow).unwrap();
        json_obj(vec![("manifest", s("help.json"))])
    };
    rpc(&mut server, TOOL_RUN_WORKFLOW, manifest("[]")).unwrap();
    // A manifest claiming an output from help must still fail normally.
    let failed = rpc(
        &mut server,
        TOOL_RUN_WORKFLOW,
        manifest(r#"["missing://example"]"#),
    )
    .unwrap_err();
    assert!(
        at(&failed, &["message"])
            .as_str()
            .unwrap()
            .contains("missing=1"),
        "{failed:?}"
    );
    let info = report(&mut server);
    assert_eq!(
        at(&info, &["readiness", "studio", "document"]),
        &s("not_initialized")
    );
    assert_eq!(server.commands_used(), 0);
}

#[test]
fn descriptor_scope_wins_and_unauthorized_actions_stay_hidden() {
    let mut read = AgentStdioServer::new(AgentGrant::default(), false);
    let info = report(&mut read);
    assert_eq!(
        at(&count(&mut read).unwrap_err(), &["code"]),
        &J::Int(POLICY_DENIED)
    );
    let text = to_json_canonical(&info).unwrap();
    for hidden in [
        "count_assets",
        "snapshot_roundtrip",
        "step_drop",
        "render_candidate",
    ] {
        assert!(!text.contains(hidden), "{hidden}");
    }
    assert!(text.contains("parse_cst"));
    assert_eq!(
        at(&info, &["capabilities", "asset_db.query", "state"]),
        &s("scope_required")
    );
    assert_eq!(
        at(&info, &["capabilities", "visual_eval.compare", "state"]),
        &s("no_provider")
    );
    assert!(help(&mut read, "graph_list").unwrap().contains("--out"));
    assert_eq!(
        at(&report(&mut read), &["readiness", "studio", "document"]),
        &s("not_initialized")
    );

    let mut grant = AgentGrant::default();
    grant.scopes.insert(PermissionScope::SceneMutate);
    grant.budget.max_commands = 1;
    let mut server = AgentStdioServer::new(grant, false);
    let info = report(&mut server);
    let db = at(&info, &["capabilities", "asset_db.query"]);
    assert_eq!(db.get("scope"), Some(&s("scene_mutate")));
    let provider = at(db, &["provider_details", "bsdb_v1"]);
    assert_eq!(provider.get("contract_scope"), Some(&s("read_only")));
    assert_eq!(provider.get("effective_scope"), Some(&s("scene_mutate")));
    assert_eq!(
        provider.get("actions"),
        Some(&J::Array(vec![s("count_assets")]))
    );
    count(&mut server).unwrap();
    let exhausted = report(&mut server);
    assert_eq!(
        at(&exhausted, &["capabilities", "asset_db.query", "state"]),
        &s("budget_exhausted")
    );
    assert!(
        !to_json_canonical(&exhausted)
            .unwrap()
            .contains("count_assets")
    );
    assert_eq!(
        at(&count(&mut server).unwrap_err(), &["code"]),
        &J::Int(BUDGET_EXCEEDED)
    );
}

#[test]
fn registered_backends_are_not_sdk_probes() {
    let mut grant = AgentGrant::default();
    grant.scopes.insert(PermissionScope::Compute);
    let mut server = AgentStdioServer::new(grant, false);
    let info = report(&mut server);
    let render = at(&info, &["capabilities", "rendering.invoke_headless"]);
    assert_eq!(render.get("state"), Some(&s("authorized")));
    let embree = at(render, &["provider_details", "embree4"]);
    assert_eq!(at(embree, &["sdk", "embree4"]), &s("unknown"));
    assert_eq!(at(embree, &["sdk", "oidn_cpu"]), &s("unknown"));
    assert_eq!(embree.get("input"), Some(&s("capability_scene")));
    assert_eq!(
        at(
            &info,
            &[
                "capabilities",
                "numerics.compute",
                "provider_details",
                "nedo_fairing",
                "maturity"
            ]
        ),
        &s("evaluated")
    );
    assert_eq!(info, report(&mut server));
    assert_eq!(server.commands_used(), 0);
}

#[test]
fn explicit_denials_hide_aliases_actions_and_model_file_writes() {
    let root = Root::new();
    let mut grant = root.grant();
    grant.model_tools = true;
    grant
        .budget
        .denied_commands
        .extend(["sim_fluid", "asset_db.query", "model.export"].map(str::to_owned));
    let mut server = AgentStdioServer::new(grant, false);
    for hidden in ["sim_fluid", "fluid_sim_bridge"] {
        let e = help(&mut server, hidden).unwrap_err();
        assert!(
            at(&e, &["message"])
                .as_str()
                .unwrap()
                .contains("no area or verb")
        );
    }
    let info = report(&mut server);
    let text = to_json_canonical(&info).unwrap();
    for hidden in [
        "sim_fluid",
        "fluid_sim_bridge",
        "count_assets",
        "snapshot_roundtrip",
        "model.export",
    ] {
        assert!(!text.contains(hidden), "{hidden}");
    }
    assert_eq!(
        at(&info, &["capabilities", "asset_db.query", "state"]),
        &s("denied")
    );
    assert_eq!(
        at(&info, &["readiness", "model", "calls", "model.eval"]),
        &s("authorized")
    );
    assert_eq!(
        at(&info, &["readiness", "model", "file_writes"]),
        &J::Bool(false)
    );
    assert_eq!(
        at(&info, &["readiness", "studio", "document"]),
        &s("not_initialized")
    );
    assert!(!root.0.join("out").exists());
}

#[test]
fn model_opt_in_without_output_allows_only_in_memory_edits() {
    let mut grant = AgentGrant {
        model_tools: true,
        ..AgentGrant::default()
    };
    grant.scopes.insert(PermissionScope::SceneMutate);
    let mut server = AgentStdioServer::new(grant, false);
    let before = report(&mut server);
    let model = at(&before, &["readiness", "model"]);
    assert_eq!(model.get("session"), Some(&s("model")));
    assert_eq!(model.get("shares_project"), Some(&J::Bool(false)));
    assert_eq!(model.get("file_writes"), Some(&J::Bool(false)));
    assert_eq!(at(model, &["calls", "model.export"]), &s("needs_output"));
    assert_eq!(at(model, &["calls", "model.eval"]), &s("authorized"));
    rpc(
        &mut server,
        "model.eval",
        json_obj(vec![("code", s("a = box(1,1,1)"))]),
    )
    .unwrap();
    let after = report(&mut server);
    assert_eq!(at(&after, &["readiness", "model", "revision"]), &J::Int(1));
    let engine = server
        .model_bridge()
        .unwrap()
        .session()
        .part("a")
        .unwrap()
        .body
        .engine();
    assert_eq!(
        at(&after, &["readiness", "model", "existing_engines"]),
        &J::Array(vec![s(engine.backend_name())])
    );
    assert_eq!(
        at(&after, &["readiness", "studio", "document"]),
        &s("not_initialized")
    );
    assert_eq!(server.commands_used(), 1);
}

#[test]
fn unavailable_sdk_cannot_make_discovery_fail_or_claim_the_backend_works() {
    // A separate process isolates the native loader caches without changing
    // the environment (or the native configuration) of other tests.
    const CHILD: &str = "FORGE_TEST_READINESS_MISSING_NATIVE";
    let root = Root::new();
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &crate::child_test::exact(
                    module_path!(),
                    "unavailable_sdk_cannot_make_discovery_fail_or_claim_the_backend_works",
                ),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("FORGE_EMBREE_DIR", root.0.join("missing-embree"))
            .env("FORGE_OCCT_DIR", root.0.join("missing-occt"))
            .env("FORGE_OCCT_BRIDGE_DIR", root.0.join("missing-occt-bridge"))
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && out.contains("MISSING_SDK_VERIFIED"),
            "{out}\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }

    let mut server = AgentStdioServer::new(root.grant(), false);
    assert!(
        help(&mut server, "cad_new")
            .unwrap()
            .contains("OCCT availability unknown")
    );
    let info = report(&mut server);
    let render = at(&info, &["capabilities", "rendering.invoke_headless"]);
    assert_eq!(
        at(render, &["provider_details", "embree4", "sdk", "embree4"]),
        &s("unknown")
    );
    assert_eq!(
        at(&info, &["readiness", "studio", "document"]),
        &s("not_initialized")
    );
    assert!(!root.0.join("out").exists());

    // Only explicit execution should attempt to load either missing library.
    let failed = rpc(
        &mut server,
        TOOL_INVOKE,
        json_obj(vec![
            ("capability_id", s("rendering.invoke_headless")),
            ("backend_id", s("embree4")),
            ("action", s("trace_rt_scene")),
        ]),
    )
    .unwrap_err();
    assert!(
        at(&failed, &["message"])
            .as_str()
            .unwrap()
            .contains("Embree"),
        "{failed:?}"
    );
    assert_eq!(server.commands_used(), 0);
    let failed = rpc(
        &mut server,
        TOOL_RUN_VERB,
        json_obj(vec![
            ("verb", s("cad_new")),
            ("args", J::Array(vec![s("occt_chamfered_block")])),
        ]),
    )
    .unwrap_err();
    assert!(
        at(&failed, &["message"]).as_str().unwrap().contains("OCCT"),
        "{failed:?}"
    );
    assert!(
        help(&mut server, "cad_part_export_step")
            .unwrap()
            .contains("no open CAD part")
    );
    assert_eq!(server.commands_used(), 1);
    println!("MISSING_SDK_VERIFIED");
}

#[test]
fn denied_routes_and_depleted_budget_do_not_advertise_mutations() {
    let root = Root::new();
    let mut grant = root.grant();
    grant.model_tools = true;
    grant.budget.max_commands = 1;
    grant
        .budget
        .denied_commands
        .extend([TOOL_INVOKE, "model.inspect"].map(str::to_owned));
    let mut server = AgentStdioServer::new(grant, false);
    let info = report(&mut server);
    assert_eq!(
        at(&info, &["readiness", "model", "file_writes"]),
        &J::Bool(true)
    );
    assert!(at(&info, &["readiness", "model"]).get("revision").is_none());
    let text = to_json_canonical(&info).unwrap();
    for hidden in [
        "parse_cst",
        "trace_rt_scene",
        "count_assets",
        "model.inspect",
    ] {
        assert!(!text.contains(hidden), "{hidden}");
    }
    assert_eq!(
        at(&count(&mut server).unwrap_err(), &["code"]),
        &J::Int(POLICY_DENIED)
    );
    assert!(help(&mut server, "set_biome").is_ok());
    fs::create_dir(root.0.join("out")).unwrap();
    fs::write(root.0.join("out/last.json"),r#"{
      "schema":"forge.workflow.v1", "name":"last command",
      "steps":[
        {"id":"edit","studio":"dcc","verb":"set_biome","args":["volcanic"],"depends_on":[],"produces":[]},
        {"id":"guide","studio":"dcc","verb":"help","args":["shell"],"depends_on":["edit"],"produces":[]}
      ]
    }"#).unwrap();
    let workflow = rpc(
        &mut server,
        TOOL_RUN_WORKFLOW,
        json_obj(vec![("manifest", s("last.json"))]),
    )
    .unwrap();
    let guide = &at(&workflow, &["steps"]).as_array().unwrap()[1];
    let shell = help(&mut server, "shell").unwrap();
    assert!(!shell.contains("create_asset"));
    assert_eq!(at(guide, &["reply"]), &s(&shell));
    assert!(help(&mut server, "set_biome").is_err());
    let exhausted = report(&mut server);
    let model = at(&exhausted, &["readiness", "model"]);
    assert_eq!(model.get("file_writes"), Some(&J::Bool(false)));
    assert_eq!(
        at(model, &["calls", "model.tx"]),
        &J::Array(vec![s("status")])
    );
    assert!(at(model, &["calls"]).get("model.eval").is_none());
    let reply = rpc(
        &mut server,
        TOOL_RUN_VERB,
        json_obj(vec![("verb", s("help"))]),
    )
    .unwrap();
    assert_eq!(reply.get("unsaved"), Some(&J::Bool(true)));
    assert_eq!(server.commands_used(), 1);
}
