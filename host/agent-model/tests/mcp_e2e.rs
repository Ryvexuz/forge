//! An agent builds a flanged plate with holes end-to-end over MCP JSON-RPC:
//! initialize -> tools/list -> eval -> inspect -> export (STEP + STL), on every brep backend.

mod common;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_model::diff::{estimate_tokens, to_text};
use common::{
    Client, FLANGED_PLATE, backends, check_binary_stl, check_step, f, get, s, scratch, text,
};

#[test]
fn flanged_plate_end_to_end_over_mcp() {
    for backend in backends() {
        let out = scratch("e2e");
        let mut c = Client::new(
            backend,
            &[
                agent_api::PermissionScope::ReadOnly,
                agent_api::PermissionScope::SceneMutate,
            ],
            Some(out.clone()),
        );

        // initialize
        let init = c.rpc(
            "initialize",
            json_obj(vec![("protocolVersion", s("2025-06-18"))]),
        );
        let result = get(&init, &["result"]);
        assert_eq!(
            get(result, &["protocolVersion"]).as_str(),
            Some("2025-06-18")
        );
        assert_eq!(
            get(result, &["serverInfo", "name"]).as_str(),
            Some("forge-model")
        );
        assert!(
            c.server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );

        // tools/list: four core modeling tools (within the 900-token budget) plus the seven
        // asset-generation tools.
        let list = c.rpc("tools/list", json_obj(vec![]));
        let tools = get(&list, &["result", "tools"]).as_array().unwrap();
        let names: Vec<&str> = tools
            .iter()
            .map(|t| get(t, &["name"]).as_str().unwrap())
            .collect();
        assert_eq!(&names[..4], ["eval", "inspect", "tx", "export"]);
        assert_eq!(
            &names[4..],
            [
                "asset_generate_image",
                "asset_edit_image",
                "asset_image_to_3d",
                "asset_remove_bg",
                "asset_job_status",
                "asset_cancel_job",
                "asset_provider_health",
            ]
        );
        let budget = estimate_tokens(&text(&agent_model::mcp::tools_list()));
        assert!(budget <= 900, "tools/list is ~{budget} tokens (budget 900)");

        // eval: the whole plate in one transaction.
        let (diff, err) = c.eval(FLANGED_PLATE);
        assert!(!err, "eval failed: {}", text(&diff));
        assert_eq!(get(&diff, &["ok"]), &JsonValue::Bool(true));
        assert_eq!(get(&diff, &["rev"]).as_i64(), Some(1));
        let part = get(&diff, &["part"]);
        assert_eq!(get(part, &["kernel"]).as_str(), Some("brep"));
        assert_eq!(get(part, &["valid"]), &JsonValue::Bool(true));
        assert_eq!(get(part, &["closed"]), &JsonValue::Bool(true));
        let bbox = get(part, &["bbox_mm"]).as_array().unwrap();
        let max = bbox[1].as_array().unwrap();
        assert_eq!((f(&max[0]), f(&max[1]), f(&max[2])), (80.0, 50.0, 38.0));

        // Analytic volume: plate (z 0..8) minus four r=3.3 holes, flush flange (z 8..38), boss
        // r=12 above the plate (z 8..27.99; its 0.01 overlap with the plate is not new volume),
        // minus the r=5 bore through plate and boss.
        let pi = std::f64::consts::PI;
        let exact =
            80.0 * 50.0 * 8.0 - 4.0 * pi * 3.3 * 3.3 * 8.0 + 80.0 * 8.0 * 30.0 + pi * 144.0 * 19.99
                - pi * 25.0 * (8.0 + 19.99);
        let vol = f(get(part, &["volume_mm3"]));
        let rel = (vol - exact).abs() / exact;
        assert!(rel < 0.01, "volume {vol} vs analytic {exact} (rel {rel})");

        // inspect: full summary of the part.
        let (summary, err) = c.tool(
            "inspect",
            json_obj(vec![("what", s("part")), ("part", s("part"))]),
        );
        assert!(!err, "{}", text(&summary));
        assert_eq!(get(&summary, &["label"]).as_str(), Some("flanged_plate"));
        let backend_name = get(&summary, &["backend"]).as_str().unwrap().to_string();
        let faceted = backend_name == "faceted";
        if backend == agent_model::BrepBackend::Faceted {
            assert!(faceted);
        }
        let feats: Vec<&str> = get(&summary, &["features"])
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            feats.contains(&"holes") && feats.contains(&"union"),
            "{feats:?}"
        );

        // export STEP (default name = label) and STL.
        let (step, err) = c.tool(
            "export",
            json_obj(vec![("part", s("part")), ("format", s("step"))]),
        );
        assert!(!err, "{}", text(&step));
        let step_path = std::path::PathBuf::from(get(&step, &["path"]).as_str().unwrap());
        assert_eq!(step_path.file_name().unwrap(), "flanged_plate.step");
        assert!(step_path.starts_with(std::fs::canonicalize(&out).unwrap()));
        let step_bytes = std::fs::read(&step_path).unwrap();
        assert_eq!(
            get(&step, &["bytes"]).as_i64(),
            Some(step_bytes.len() as i64)
        );
        assert_eq!(
            get(&step, &["sha256"]).as_str().unwrap(),
            foundation::sha256::sha256_hex(&step_bytes)
        );
        let step_vol = check_step(&step_bytes, faceted);
        assert!(
            (step_vol - vol).abs() / vol < 1e-3,
            "STEP volume {step_vol} vs {vol}"
        );

        let (stl, err) = c.tool(
            "export",
            json_obj(vec![
                ("part", s("part")),
                ("format", s("stl")),
                ("name", s("plate_mesh")),
            ]),
        );
        assert!(!err, "{}", text(&stl));
        let stl_bytes = std::fs::read(get(&stl, &["path"]).as_str().unwrap()).unwrap();
        let (tris, stl_vol) = check_binary_stl(&stl_bytes);
        assert!(tris > 100);
        assert!(
            (stl_vol - vol).abs() / vol < 0.01,
            "STL volume {stl_vol} vs {vol}"
        );

        // Fused eval + export in one round trip.
        let (fused, err) = c.tool(
            "eval",
            json_obj(vec![
                ("code", s("thin = part | move(0, 0, 1)")),
                (
                    "out",
                    JsonValue::Array(vec![json_obj(vec![
                        ("part", s("thin")),
                        ("format", s("stl")),
                    ])]),
                ),
            ]),
        );
        assert!(!err, "{}", text(&fused));
        let exports = get(&fused, &["exports"]).as_array().unwrap();
        assert!(
            get(&exports[0], &["path"])
                .as_str()
                .unwrap()
                .ends_with("thin.stl")
        );

        let _ = std::fs::remove_dir_all(&out);
    }
}

#[test]
fn policy_gate_read_only_and_export_root() {
    // Default grant: read-only, no export root.
    let mut c = Client::new(
        agent_model::BrepBackend::Faceted,
        &[agent_api::PermissionScope::ReadOnly],
        None,
    );
    let (code, _) = c.tool_rpc_error("inspect", json_obj(vec![]));
    assert_eq!(code, agent_model::mcp::NOT_INITIALIZED);
    c.rpc("initialize", json_obj(vec![]));
    let (code, kind) = c.tool_rpc_error("eval", json_obj(vec![("code", s("a = box(1,1,1)"))]));
    assert_eq!(
        (code, kind.as_str()),
        (agent_model::mcp::POLICY_DENIED, "policy_denied")
    );
    let (code, _) = c.tool_rpc_error("tx", json_obj(vec![("op", s("undo"))]));
    assert_eq!(code, agent_model::mcp::POLICY_DENIED);
    let (status, err) = c.tool("tx", json_obj(vec![("op", s("status"))]));
    assert!(!err);
    assert_eq!(get(&status, &["rev"]).as_i64(), Some(0));
    let (topics, err) = c.tool("inspect", json_obj(vec![("topic", s("dsl"))]));
    assert!(!err && get(&topics, &["doc"]).as_str().unwrap().contains("holes("));
    let (code, _) = c.tool_rpc_error(
        "export",
        json_obj(vec![("part", s("a")), ("format", s("stl"))]),
    );
    assert_eq!(code, agent_model::mcp::POLICY_DENIED);

    // scene_mutate without --out: eval works, export is refused.
    let mut c = Client::ready(agent_model::BrepBackend::Faceted, None);
    assert!(!c.eval("a = box(1,1,1)").1);
    let (code, kind) = c.tool_rpc_error(
        "export",
        json_obj(vec![("part", s("a")), ("format", s("stl"))]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_model::mcp::POLICY_DENIED, "policy_denied")
    );

    // Unknown tools and arguments are invalid params.
    let (code, _) = c.tool_rpc_error("render", json_obj(vec![]));
    assert_eq!(code, agent_api::mcp::INVALID_PARAMS);
    let (code, _) = c.tool_rpc_error(
        "eval",
        json_obj(vec![
            ("code", s("a = box(1,1,1)")),
            ("bogus", JsonValue::Bool(true)),
        ]),
    );
    assert_eq!(code, agent_api::mcp::INVALID_PARAMS);

    // --deny blocks a tool before scope checks.
    let mut c = Client::ready(agent_model::BrepBackend::Faceted, None);
    let mut cfg_deny = agent_model::ServerConfig::default();
    cfg_deny.deny.insert("inspect".into());
    c.server =
        agent_model::McpServer::new(common::session(agent_model::BrepBackend::Faceted), cfg_deny);
    c.rpc("initialize", json_obj(vec![]));
    let (code, _) = c.tool_rpc_error("inspect", json_obj(vec![]));
    assert_eq!(code, agent_model::mcp::POLICY_DENIED);

    // Malformed lines get JSON-RPC errors, not panics.
    let r = c.server.handle_line("{not json").unwrap();
    assert!(r.contains("-32700"));
}

#[test]
fn tools_list_and_diff_are_compact() {
    let list = agent_model::mcp::tools_list();
    let t = estimate_tokens(&to_text(&list));
    assert!(t <= 900, "tools/list ~{t} tokens");
    assert!(t >= 300, "estimator sanity: ~{t} tokens");
}
