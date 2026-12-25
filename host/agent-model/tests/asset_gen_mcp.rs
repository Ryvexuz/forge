//! End-to-end MCP JSON-RPC tests for the asset-generation tool surface.
//!
//! Covers:
//! 1. `tools/list` schema exposure for the compact `asset_gen` tool (all 7 ops in `op` enum)
//!    alongside the 4 modeling tools, within the 900-token budget.
//! 2. Policy enforcement (`ReadOnly` defaults, `--deny` on both `asset_gen` and per-op alias
//!    names, missing `--out` root).
//! 3. Schema and safety validation (`INVALID_PARAMS`, non-finite/out-of-range numbers, strict
//!    base64 rejection, path traversal, and Unix symlink escapes on both `save_rel_path` and
//!    `source_path`, plus missing/unknown/invalid `op` on `asset_gen` and unknown `op` on aliases).
//! 4. Full deterministic workflow with `DeterministicMockProvider` via both multiplexed `asset_gen`
//!    and direct alias tool names (sync + async staged + cancellation + `provider_id` override +
//!    artifact sha256/byte-length/header checks).
//! 5. Graceful offline fallback using the default `AssetGenRegistry::with_offline_default()`.

mod common;

use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::PathBuf;

use agent_api::asset_gen::{
    AssetGenRegistry, DeterministicMockProvider, MockProviderConfig, OFFLINE_PROVIDER_ID,
};
use agent_api::mcp::json_obj;
use agent_api::{JsonValue, PermissionScope, parse_json};
use agent_model::asset_gen_tools::{
    ASSET_GEN_OPS, MAX_SOURCE_IMAGE_BYTES, TOOL_ASSET_GEN, TOOL_CANCEL_JOB, TOOL_EDIT_IMAGE,
    TOOL_GENERATE_IMAGE, TOOL_IMAGE_TO_3D, TOOL_JOB_STATUS, TOOL_PROVIDER_HEALTH, TOOL_REMOVE_BG,
    base64_encode,
};
use agent_model::diff::estimate_tokens;
use agent_model::{BrepBackend, McpServer, ServerConfig};
use common::{Client, f, get, s, scratch, session, text};

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn client_with_registry(
    scopes: &[PermissionScope],
    deny: &[&str],
    out: Option<PathBuf>,
    registry: Option<AssetGenRegistry>,
    init: bool,
) -> Client {
    let mut c = Client::new(BrepBackend::Faceted, scopes, None);
    let cfg = ServerConfig {
        scopes: scopes.iter().copied().collect(),
        deny: deny.iter().map(|d| (*d).to_string()).collect(),
        out_root: out,
        create_out_root: false,
    };
    let server = McpServer::new(session(BrepBackend::Faceted), cfg);
    c.server = match registry {
        Some(reg) => server.with_asset_gen_registry(reg),
        None => server,
    };
    if init {
        let r = c.rpc(
            "initialize",
            json_obj(vec![("protocolVersion", s("2025-06-18"))]),
        );
        assert!(r.get("result").is_some(), "initialize failed: {}", text(&r));
    }
    c
}

fn mock_registry(cfg: MockProviderConfig) -> AssetGenRegistry {
    let id = cfg.provider_id.clone();
    let mut reg = AssetGenRegistry::with_offline_default();
    reg.register(Box::new(DeterministicMockProvider::new(cfg)));
    reg.set_active(id).expect("activate mock provider");
    reg
}

fn default_mock_registry(id: &str) -> AssetGenRegistry {
    mock_registry(MockProviderConfig {
        provider_id: id.to_string(),
        display_name: format!("Mock {id}"),
        ..Default::default()
    })
}

fn assert_valid_png_bytes(bytes: &[u8]) {
    assert!(bytes.len() > 33, "PNG too short: {}", bytes.len());
    assert_eq!(&bytes[0..8], PNG_MAGIC, "invalid PNG magic");
    assert_eq!(&bytes[12..16], b"IHDR", "missing IHDR chunk");
    assert!(bytes.windows(4).any(|w| w == b"IEND"), "missing IEND chunk");
}

fn assert_valid_glb_bytes(bytes: &[u8]) {
    assert!(bytes.len() >= 20, "GLB too short: {}", bytes.len());
    assert_eq!(&bytes[0..4], b"glTF", "invalid GLB magic");
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    assert_eq!(version, 2, "GLB version must be 2");
    let total_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    assert_eq!(total_len, bytes.len(), "GLB length mismatch");
}

fn assert_saved_artifact_matches(
    out_canon: &std::path::Path,
    artifact: &JsonValue,
    expected_rel: &str,
) -> Vec<u8> {
    assert!(
        artifact.get("bytes").is_none(),
        "artifact JSON must not embed raw bytes"
    );
    let saved_path = PathBuf::from(get(artifact, &["saved_path"]).as_str().unwrap());
    assert_eq!(
        get(artifact, &["saved_rel_path"]).as_str(),
        Some(expected_rel)
    );
    assert!(
        saved_path.starts_with(out_canon),
        "saved path {} escaped {}",
        saved_path.display(),
        out_canon.display()
    );
    let bytes = std::fs::read(&saved_path).expect("saved artifact readable");
    let byte_len = get(artifact, &["byte_len"]).as_i64().unwrap();
    assert_eq!(byte_len, bytes.len() as i64);
    let expected_sha = foundation::sha256::sha256_hex(&bytes);
    assert_eq!(get(artifact, &["sha256_hex"]).as_str(), Some(expected_sha.as_str()));
    bytes
}

#[test]
fn tools_list_exposes_compact_asset_gen_tool_within_budget() {
    let mut c = client_with_registry(&[PermissionScope::ReadOnly], &[], None, None, true);
    let list = c.rpc("tools/list", json_obj(vec![]));
    let result = get(&list, &["result"]);
    let tools = get(result, &["tools"]).as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|t| get(t, &["name"]).as_str().unwrap())
        .collect();
    assert_eq!(names, ["eval", "inspect", "tx", "export", TOOL_ASSET_GEN]);

    for tool in tools {
        let name = get(tool, &["name"]).as_str().unwrap();
        let desc = get(tool, &["description"]).as_str().unwrap();
        assert!(!desc.trim().is_empty(), "empty description for {name}");
        let schema = get(tool, &["inputSchema"]);
        assert_eq!(get(schema, &["type"]).as_str(), Some("object"));
        assert!(
            get(schema, &["properties"]).as_object().is_some(),
            "missing properties object for {name}"
        );
    }

    let asset_gen = tools
        .iter()
        .find(|t| get(t, &["name"]).as_str() == Some(TOOL_ASSET_GEN))
        .unwrap();
    let schema = get(asset_gen, &["inputSchema"]);
    assert_eq!(
        schema.get("additionalProperties"),
        Some(&JsonValue::Bool(false)),
        "asset_gen schema should forbid additionalProperties"
    );
    let required: Vec<&str> = get(schema, &["required"])
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(required, ["op"]);

    let props = get(schema, &["properties"]).as_object().unwrap();
    let op_enum: Vec<&str> = get(get(schema, &["properties", "op"]), &["enum"])
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(op_enum, ASSET_GEN_OPS);

    let expected_keys: BTreeSet<&str> = [
        "op",
        "prompt",
        "negative_prompt",
        "width",
        "height",
        "seed",
        "steps",
        "guidance_scale",
        "format",
        "source_image_base64",
        "source_path",
        "mask_image_base64",
        "strength",
        "target_polycount",
        "mesh_format",
        "generate_textures",
        "alpha_matting",
        "job_id",
        "provider_id",
        "save_rel_path",
    ]
    .into_iter()
    .collect();
    let actual_keys: BTreeSet<&str> = props.keys().map(String::as_str).collect();
    assert_eq!(actual_keys, expected_keys);

    let strength = get(schema, &["properties", "strength"]);
    assert_eq!(get(strength, &["type"]).as_str(), Some("number"));
    assert_eq!(f(get(strength, &["minimum"])), 0.0);
    assert_eq!(f(get(strength, &["maximum"])), 1.0);

    let budget = estimate_tokens(&text(result));
    assert!(budget <= 900, "tools/list is ~{budget} tokens (budget 900)");
}

#[test]
fn policy_enforcement_read_only_deny_list_and_missing_out_root() {
    let reg = default_mock_registry("mock");
    // Uninitialized calls are rejected before policy/tool execution.
    let mut uninit = client_with_registry(&[PermissionScope::ReadOnly], &[], None, Some(reg), false);
    let (code, kind) = uninit.tool_rpc_error(TOOL_PROVIDER_HEALTH, json_obj(vec![]));
    assert_eq!((code, kind.as_str()), (agent_model::mcp::NOT_INITIALIZED, "not_initialized"));

    // Default read-only server allows health and job_status, denies all 5 mutating tools.
    let mut ro = client_with_registry(
        &[PermissionScope::ReadOnly],
        &[],
        None,
        Some(default_mock_registry("mock")),
        true,
    );
    let (health, is_err) = ro.tool(TOOL_PROVIDER_HEALTH, json_obj(vec![]));
    assert!(!is_err, "health should succeed: {}", text(&health));
    assert_eq!(get(&health, &["ok"]), &JsonValue::Bool(true));

    // job_status passes policy gate and returns a structured job_not_found error.
    let (status, is_err) = ro.tool(TOOL_JOB_STATUS, json_obj(vec![("job_id", s("missing-job"))]));
    assert!(is_err, "unknown job should return isError: true");
    assert_eq!(get(&status, &["ok"]), &JsonValue::Bool(false));
    assert_eq!(get(&status, &["error", "kind"]).as_str(), Some("job_not_found"));

    let tiny_b64 = base64_encode(b"img");
    for (tool, args) in [
        (TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", s("crate"))])),
        (
            TOOL_EDIT_IMAGE,
            json_obj(vec![
                ("source_image_base64", s(&tiny_b64)),
                ("prompt", s("moss")),
            ]),
        ),
        (
            TOOL_IMAGE_TO_3D,
            json_obj(vec![("source_image_base64", s(&tiny_b64))]),
        ),
        (
            TOOL_REMOVE_BG,
            json_obj(vec![("source_image_base64", s(&tiny_b64))]),
        ),
        (TOOL_CANCEL_JOB, json_obj(vec![("job_id", s("job-1"))])),
    ] {
        let (code, kind) = ro.tool_rpc_error(tool, args);
        assert_eq!(
            (code, kind.as_str()),
            (agent_model::mcp::POLICY_DENIED, "policy_denied"),
            "expected POLICY_DENIED for {tool}"
        );
    }

    // --deny blocks specific asset-gen tools, including read-only ones.
    let mut denied = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[TOOL_PROVIDER_HEALTH, TOOL_JOB_STATUS, TOOL_GENERATE_IMAGE],
        None,
        Some(default_mock_registry("mock")),
        true,
    );
    for (tool, args) in [
        (TOOL_PROVIDER_HEALTH, json_obj(vec![])),
        (TOOL_JOB_STATUS, json_obj(vec![("job_id", s("j"))])),
        (TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", s("crate"))])),
    ] {
        let (code, kind) = denied.tool_rpc_error(tool, args);
        assert_eq!(
            (code, kind.as_str()),
            (agent_model::mcp::POLICY_DENIED, "policy_denied"),
            "expected --deny POLICY_DENIED for {tool}"
        );
    }

    // SceneMutate without --out allows in-memory generation, refuses filesystem paths.
    let mut no_out = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[],
        None,
        Some(default_mock_registry("mock")),
        true,
    );
    let (ok_gen, is_err) = no_out.tool(TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", s("brick"))]));
    assert!(!is_err, "in-memory gen should work: {}", text(&ok_gen));

    let (code, kind) = no_out.tool_rpc_error(
        TOOL_GENERATE_IMAGE,
        json_obj(vec![
            ("prompt", s("brick")),
            ("save_rel_path", s("out.png")),
        ]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_model::mcp::POLICY_DENIED, "policy_denied")
    );
    let (code, kind) = no_out.tool_rpc_error(
        TOOL_REMOVE_BG,
        json_obj(vec![("source_path", s("in.png"))]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_model::mcp::POLICY_DENIED, "policy_denied")
    );
}

#[test]
fn schema_validation_rejects_bad_types_numbers_and_base64() {
    let out = scratch("asset-gen-validation");
    let mut c = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[],
        Some(out.clone()),
        Some(default_mock_registry("mock")),
        true,
    );
    let ok_b64 = base64_encode(b"pixels");
    let bad = |c: &mut Client, tool: &str, args: JsonValue| {
        let (code, kind) = c.tool_rpc_error(tool, args);
        assert_eq!(
            (code, kind.as_str()),
            (agent_api::mcp::INVALID_PARAMS, "invalid_params"),
            "expected INVALID_PARAMS for {tool}"
        );
    };

    // Missing, blank, wrong type, unknown arg.
    bad(&mut c, TOOL_GENERATE_IMAGE, json_obj(vec![]));
    bad(&mut c, TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", s("   "))]));
    bad(&mut c, TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", JsonValue::Int(7))]));
    bad(
        &mut c,
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ok")), ("bogus", JsonValue::Bool(true))]),
    );
    bad(
        &mut c,
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ok")), ("width", JsonValue::Int(0))]),
    );
    bad(
        &mut c,
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ok")), ("height", JsonValue::Int(0))]),
    );
    bad(
        &mut c,
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ok")), ("steps", JsonValue::Int(0))]),
    );
    bad(
        &mut c,
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ok")), ("width", JsonValue::Int(u32::MAX as i64 + 1))]),
    );
    bad(
        &mut c,
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ok")), ("guidance_scale", JsonValue::Float(-0.1))]),
    );
    bad(
        &mut c,
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ok")), ("guidance_scale", s("NaN"))]),
    );
    bad(
        &mut c,
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ok")), ("guidance_scale", JsonValue::Float(1e39))]),
    );
    bad(&mut c, TOOL_JOB_STATUS, json_obj(vec![]));
    bad(&mut c, TOOL_JOB_STATUS, json_obj(vec![("job_id", s(""))]));
    bad(&mut c, TOOL_CANCEL_JOB, json_obj(vec![("job_id", JsonValue::Int(1))]));

    // Non-object arguments.
    bad(&mut c, TOOL_PROVIDER_HEALTH, JsonValue::Array(vec![]));

    // Non-finite JSON tokens are rejected by JSON-RPC parser.
    for raw_num in ["NaN", "Infinity", "-Infinity"] {
        let raw = format!(
            r#"{{"jsonrpc":"2.0","id":999,"method":"tools/call","params":{{"name":"asset_edit_image","arguments":{{"source_image_base64":"{ok_b64}","prompt":"x","strength":{raw_num}}}}}}}"#
        );
        let reply = c.server.handle_line(&raw).expect("reply expected");
        let parsed = parse_json(&reply).expect("valid error JSON");
        let code = get(&parsed, &["error", "code"]).as_i64().unwrap();
        assert!(
            code == agent_api::mcp::PARSE_ERROR || code == agent_api::mcp::INVALID_PARAMS,
            "unexpected code {code} for {raw_num}"
        );
    }

    // Out-of-range and non-finite (f32-overflowing) strength.
    for strength in [
        JsonValue::Float(-0.01),
        JsonValue::Float(1.01),
        JsonValue::Float(1e39),
        JsonValue::Float(-1e39),
        s("NaN"),
        s("inf"),
    ] {
        bad(
            &mut c,
            TOOL_EDIT_IMAGE,
            json_obj(vec![
                ("source_image_base64", s(&ok_b64)),
                ("prompt", s("sharpen")),
                ("strength", strength),
            ]),
        );
    }

    // target_polycount must be positive integer.
    bad(
        &mut c,
        TOOL_IMAGE_TO_3D,
        json_obj(vec![
            ("source_image_base64", s(&ok_b64)),
            ("target_polycount", JsonValue::Int(0)),
        ]),
    );
    bad(
        &mut c,
        TOOL_IMAGE_TO_3D,
        json_obj(vec![
            ("source_image_base64", s(&ok_b64)),
            ("generate_textures", s("yes")),
        ]),
    );

    // Mutually exclusive / required source_image_base64 vs source_path.
    bad(&mut c, TOOL_REMOVE_BG, json_obj(vec![]));
    bad(
        &mut c,
        TOOL_REMOVE_BG,
        json_obj(vec![
            ("source_image_base64", s(&ok_b64)),
            ("source_path", s("a.png")),
        ]),
    );
    bad(&mut c, TOOL_EDIT_IMAGE, json_obj(vec![("prompt", s("x"))]));
    bad(&mut c, TOOL_IMAGE_TO_3D, json_obj(vec![]));

    // Strict RFC 4648 base64 rejection.
    for bad_b64 in [
        "",
        "abc",
        "ab!=",
        "ab==",
        "abb=",
        "AA==AAAA",
        "AA=A",
        "A===",
        "AA BB",
    ] {
        bad(
            &mut c,
            TOOL_REMOVE_BG,
            json_obj(vec![("source_image_base64", s(bad_b64))]),
        );
        bad(
            &mut c,
            TOOL_EDIT_IMAGE,
            json_obj(vec![
                ("source_image_base64", s(&ok_b64)),
                ("mask_image_base64", s(bad_b64)),
                ("prompt", s("mask")),
            ]),
        );
    }

    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn path_traversal_and_symlink_escapes_are_rejected() {
    let out = scratch("asset-gen-out");
    let outside = scratch("asset-gen-outside");
    let outside_file = outside.join("secret.png");
    std::fs::write(&outside_file, b"outside-secret").unwrap();
    let subdir = out.join("existing_dir");
    std::fs::create_dir_all(&subdir).unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_file, out.join("link_file.png")).unwrap();
        std::os::unix::fs::symlink(&outside, out.join("link_dir")).unwrap();
    }

    let mut c = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[],
        Some(out.clone()),
        Some(default_mock_registry("mock")),
        true,
    );

    let traversal_paths = [
        "../escape.png",
        "nested/../../escape.png",
        "/etc/passwd",
        "sub\\escape.png",
        "dir/",
        ".",
        "   ",
        "bad\0name.png",
        "existing_dir",
        #[cfg(unix)]
        "link_file.png",
        #[cfg(unix)]
        "link_dir/secret.png",
        #[cfg(unix)]
        "link_dir/new_out.png",
    ];

    for p in traversal_paths {
        let (code, kind) = c.tool_rpc_error(
            TOOL_GENERATE_IMAGE,
            json_obj(vec![("prompt", s("wall")), ("save_rel_path", s(p))]),
        );
        assert_eq!(
            (code, kind.as_str()),
            (agent_api::mcp::INVALID_PARAMS, "invalid_params"),
            "save_rel_path `{p}` must be rejected"
        );

        let (code, kind) =
            c.tool_rpc_error(TOOL_REMOVE_BG, json_obj(vec![("source_path", s(p))]));
        assert_eq!(
            (code, kind.as_str()),
            (agent_api::mcp::INVALID_PARAMS, "invalid_params"),
            "source_path `{p}` must be rejected"
        );
    }

    // Missing source file is rejected.
    let (code, kind) = c.tool_rpc_error(
        TOOL_REMOVE_BG,
        json_obj(vec![("source_path", s("does_not_exist.png"))]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_api::mcp::INVALID_PARAMS, "invalid_params")
    );

    // Ensure outside secret was untouched and no stray file appeared outside out_root.
    assert_eq!(std::fs::read(&outside_file).unwrap(), b"outside-secret");
    assert!(!outside.join("new_out.png").exists());

    let _ = std::fs::remove_dir_all(&out);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn full_deterministic_mock_workflow_and_provider_override() {
    let out = scratch("asset-gen-workflow");
    let out_canon = foundation::path::canonicalize(&out).unwrap();

    let mut reg = AssetGenRegistry::with_offline_default();
    reg.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "mock_a".to_string(),
        display_name: "Mock A".to_string(),
        ..Default::default()
    })));
    reg.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "mock_b".to_string(),
        display_name: "Mock B".to_string(),
        async_staged: true,
        async_steps: 2,
        ..Default::default()
    })));
    reg.set_active("mock_a").unwrap();

    let mut c = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[],
        Some(out.clone()),
        Some(reg),
        true,
    );

    // 1. Health probe.
    let (health, is_err) = c.tool(TOOL_PROVIDER_HEALTH, json_obj(vec![]));
    assert!(!is_err, "{}", text(&health));
    assert_eq!(get(&health, &["ok"]), &JsonValue::Bool(true));
    assert_eq!(get(&health, &["active_provider_id"]).as_str(), Some("mock_a"));
    assert_eq!(get(&health, &["selected_health", "state"]).as_str(), Some("healthy"));
    assert!(get(&health, &["providers"]).as_array().unwrap().len() >= 3);

    // 2. Generate image + deterministic seed repeatability + safe nested save_rel_path.
    let (gen1, is_err) = c.tool(
        TOOL_GENERATE_IMAGE,
        json_obj(vec![
            ("prompt", s("weathered limestone")),
            ("width", JsonValue::Int(64)),
            ("height", JsonValue::Int(64)),
            ("seed", JsonValue::Int(77)),
            ("steps", JsonValue::Int(4)),
            ("save_rel_path", s("textures/limestone.png")),
        ]),
    );
    assert!(!is_err, "{}", text(&gen1));
    assert_eq!(get(&gen1, &["ok"]), &JsonValue::Bool(true));
    assert_eq!(get(&gen1, &["provider_id"]).as_str(), Some("mock_a"));
    assert_eq!(get(&gen1, &["state"]).as_str(), Some("succeeded"));
    assert_eq!(get(&gen1, &["seed_used"]).as_i64(), Some(77));
    assert_eq!(get(&gen1, &["saved_paths"]).as_array().unwrap().len(), 1);
    let art1 = &get(&gen1, &["artifacts"]).as_array().unwrap()[0];
    let bytes1 = assert_saved_artifact_matches(&out_canon, art1, "textures/limestone.png");
    assert_valid_png_bytes(&bytes1);
    let sha1 = get(art1, &["sha256_hex"]).as_str().unwrap().to_string();

    let (gen1_repeat, is_err) = c.tool(
        TOOL_GENERATE_IMAGE,
        json_obj(vec![
            ("prompt", s("weathered limestone")),
            ("width", JsonValue::Int(64)),
            ("height", JsonValue::Int(64)),
            ("seed", JsonValue::Int(77)),
            ("steps", JsonValue::Int(4)),
        ]),
    );
    assert!(!is_err);
    let sha1_repeat = get(&get(&gen1_repeat, &["artifacts"]).as_array().unwrap()[0], &["sha256_hex"])
        .as_str()
        .unwrap();
    assert_eq!(sha1, sha1_repeat, "same seed must be deterministic");

    let (gen_diff_seed, is_err) = c.tool(
        TOOL_GENERATE_IMAGE,
        json_obj(vec![
            ("prompt", s("weathered limestone")),
            ("width", JsonValue::Int(64)),
            ("height", JsonValue::Int(64)),
            ("seed", JsonValue::Int(78)),
            ("steps", JsonValue::Int(4)),
        ]),
    );
    assert!(!is_err);
    let sha_diff = get(&get(&gen_diff_seed, &["artifacts"]).as_array().unwrap()[0], &["sha256_hex"])
        .as_str()
        .unwrap();
    assert_ne!(sha1, sha_diff, "different seed must produce different artifact");

    // 3. Edit image via source_image_base64 (with mask) and via source_path.
    let (edit_b64, is_err) = c.tool(
        TOOL_EDIT_IMAGE,
        json_obj(vec![
            ("source_image_base64", s(&base64_encode(&bytes1))),
            ("mask_image_base64", s(&base64_encode(&[255, 0, 255, 0]))),
            ("prompt", s("add moss")),
            ("strength", JsonValue::Float(0.6)),
            ("seed", JsonValue::Int(12)),
        ]),
    );
    assert!(!is_err, "{}", text(&edit_b64));
    assert_eq!(get(&edit_b64, &["state"]).as_str(), Some("succeeded"));

    let (edit_path, is_err) = c.tool(
        TOOL_EDIT_IMAGE,
        json_obj(vec![
            ("source_path", s("textures/limestone.png")),
            ("prompt", s("add cracks")),
            ("strength", JsonValue::Float(0.5)),
            ("save_rel_path", s("textures/limestone_cracked.png")),
        ]),
    );
    assert!(!is_err, "{}", text(&edit_path));
    let edit_bytes = assert_saved_artifact_matches(
        &out_canon,
        &get(&edit_path, &["artifacts"]).as_array().unwrap()[0],
        "textures/limestone_cracked.png",
    );
    assert_valid_png_bytes(&edit_bytes);

    // 4. Image-to-3D (GLB saved to disk, OBJ in memory).
    let (mesh_glb, is_err) = c.tool(
        TOOL_IMAGE_TO_3D,
        json_obj(vec![
            ("source_path", s("textures/limestone_cracked.png")),
            ("prompt", s("ancient pillar")),
            ("target_polycount", JsonValue::Int(256)),
            ("mesh_format", s("glb")),
            ("save_rel_path", s("meshes/pillar.glb")),
        ]),
    );
    assert!(!is_err, "{}", text(&mesh_glb));
    let glb_bytes = assert_saved_artifact_matches(
        &out_canon,
        &get(&mesh_glb, &["artifacts"]).as_array().unwrap()[0],
        "meshes/pillar.glb",
    );
    assert_valid_glb_bytes(&glb_bytes);

    let (mesh_obj, is_err) = c.tool(
        TOOL_IMAGE_TO_3D,
        json_obj(vec![
            ("source_image_base64", s(&base64_encode(&bytes1))),
            ("mesh_format", s("obj")),
        ]),
    );
    assert!(!is_err, "{}", text(&mesh_obj));
    assert_eq!(
        get(&get(&mesh_obj, &["artifacts"]).as_array().unwrap()[0], &["kind"]).as_str(),
        Some("mesh_obj")
    );

    // 5. Remove background (saved RGBA PNG).
    let (rm_bg, is_err) = c.tool(
        TOOL_REMOVE_BG,
        json_obj(vec![
            ("source_path", s("textures/limestone.png")),
            ("alpha_matting", JsonValue::Bool(true)),
            ("save_rel_path", s("textures/limestone_cutout.png")),
        ]),
    );
    assert!(!is_err, "{}", text(&rm_bg));
    let cutout_bytes = assert_saved_artifact_matches(
        &out_canon,
        &get(&rm_bg, &["artifacts"]).as_array().unwrap()[0],
        "textures/limestone_cutout.png",
    );
    assert_valid_png_bytes(&cutout_bytes);
    assert_eq!(cutout_bytes[25], 6, "remove_bg output must be RGBA color type 6");

    // 6. provider_id override routes to async staged mock_b and restores active mock_a.
    let (async_gen, is_err) = c.tool(
        TOOL_GENERATE_IMAGE,
        json_obj(vec![
            ("prompt", s("night sky")),
            ("provider_id", s("mock_b")),
            ("seed", JsonValue::Int(5)),
        ]),
    );
    assert!(!is_err, "{}", text(&async_gen));
    assert_eq!(get(&async_gen, &["provider_id"]).as_str(), Some("mock_b"));
    assert_eq!(get(&async_gen, &["state"]).as_str(), Some("queued"));
    assert!(get(&async_gen, &["artifacts"]).as_array().unwrap().is_empty());
    let job_id = get(&async_gen, &["job_id"]).as_str().unwrap().to_string();

    // Active provider must still be mock_a after temporary override.
    let (health_after, is_err) = c.tool(TOOL_PROVIDER_HEALTH, json_obj(vec![]));
    assert!(!is_err);
    assert_eq!(get(&health_after, &["active_provider_id"]).as_str(), Some("mock_a"));

    // Poll async job on mock_b: queued -> running -> succeeded.
    let (st1, is_err) = c.tool(TOOL_JOB_STATUS, json_obj(vec![("job_id", s(&job_id))]));
    assert!(!is_err, "{}", text(&st1));
    assert_eq!(get(&st1, &["state"]).as_str(), Some("running"));
    assert!(f(get(&st1, &["progress"])) > 0.0 && f(get(&st1, &["progress"])) < 1.0);

    let (st2, is_err) = c.tool(TOOL_JOB_STATUS, json_obj(vec![("job_id", s(&job_id))]));
    assert!(!is_err, "{}", text(&st2));
    assert_eq!(get(&st2, &["state"]).as_str(), Some("succeeded"));
    assert_eq!(get(&st2, &["artifacts"]).as_array().unwrap().len(), 1);

    // Cancelling a succeeded job leaves it succeeded.
    let (cancel_done, is_err) = c.tool(TOOL_CANCEL_JOB, json_obj(vec![("job_id", s(&job_id))]));
    assert!(!is_err);
    assert_eq!(get(&cancel_done, &["state"]).as_str(), Some("succeeded"));

    // Cancel an in-flight queued job.
    let (q2, is_err) = c.tool(
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("cancel me")), ("provider_id", s("mock_b"))]),
    );
    assert!(!is_err);
    let q2_id = get(&q2, &["job_id"]).as_str().unwrap().to_string();
    let (cancelled, is_err) = c.tool(TOOL_CANCEL_JOB, json_obj(vec![("job_id", s(&q2_id))]));
    assert!(!is_err, "{}", text(&cancelled));
    assert_eq!(get(&cancelled, &["state"]).as_str(), Some("cancelled"));
    let (q2_after, is_err) = c.tool(TOOL_JOB_STATUS, json_obj(vec![("job_id", s(&q2_id))]));
    assert!(!is_err);
    assert_eq!(get(&q2_after, &["state"]).as_str(), Some("cancelled"));

    // Unknown provider_id override fails cleanly without changing active provider.
    let (bad_prov, is_err) = c.tool(
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("prompt", s("ghost")), ("provider_id", s("ghost"))]),
    );
    assert!(is_err);
    assert_eq!(get(&bad_prov, &["error", "kind"]).as_str(), Some("provider_not_found"));
    let (health_final, is_err) = c.tool(TOOL_PROVIDER_HEALTH, json_obj(vec![]));
    assert!(!is_err);
    assert_eq!(get(&health_final, &["active_provider_id"]).as_str(), Some("mock_a"));

    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn graceful_offline_fallback_never_crashes_mcp_server() {
    for explicit in [false, true] {
        let reg = if explicit {
            Some(AssetGenRegistry::with_offline_default())
        } else {
            None
        };
        let mut c = client_with_registry(
            &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
            &[],
            None,
            reg,
            true,
        );

        let (health, is_err) = c.tool(TOOL_PROVIDER_HEALTH, json_obj(vec![]));
        assert!(!is_err, "health should succeed when offline");
        assert_eq!(
            get(&health, &["active_provider_id"]).as_str(),
            Some(OFFLINE_PROVIDER_ID)
        );
        assert_eq!(
            get(&health, &["selected_health", "state"]).as_str(),
            Some("offline")
        );

        let b64 = base64_encode(b"sample");
        for (tool, args) in [
            (TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", s("tree"))])),
            (
                TOOL_EDIT_IMAGE,
                json_obj(vec![
                    ("source_image_base64", s(&b64)),
                    ("prompt", s("snow")),
                ]),
            ),
            (
                TOOL_IMAGE_TO_3D,
                json_obj(vec![("source_image_base64", s(&b64))]),
            ),
            (TOOL_REMOVE_BG, json_obj(vec![("source_image_base64", s(&b64))])),
        ] {
            let (resp, is_err) = c.tool(tool, args);
            assert!(is_err, "{tool} should return structured offline error");
            assert_eq!(get(&resp, &["ok"]), &JsonValue::Bool(false));
            assert_eq!(get(&resp, &["error", "kind"]).as_str(), Some("offline"));
            assert_eq!(
                get(&resp, &["error", "provider_id"]).as_str(),
                Some(OFFLINE_PROVIDER_ID)
            );
            assert_eq!(get(&resp, &["error", "retryable"]), &JsonValue::Bool(true));
            let msg = get(&resp, &["error", "message"]).as_str().unwrap();
            let hint = get(&resp, &["error", "hint"]).as_str().unwrap();
            assert!(msg.len() >= 16, "offline message should be actionable: {msg}");
            assert!(!hint.trim().is_empty(), "offline hint should be non-empty");
        }

        // Server remains healthy and handles subsequent requests.
        let list = c.rpc("tools/list", json_obj(vec![]));
        assert_eq!(get(&list, &["result", "tools"]).as_array().unwrap().len(), 5);
        let (health2, is_err) = c.tool(TOOL_PROVIDER_HEALTH, json_obj(vec![]));
        assert!(!is_err);
        assert_eq!(get(&health2, &["ok"]), &JsonValue::Bool(true));
    }

    // Also verify newline-delimited serve() loop keeps running after offline errors.
    let cfg = ServerConfig {
        scopes: [PermissionScope::ReadOnly, PermissionScope::SceneMutate]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let mut server = McpServer::new(session(BrepBackend::Faceted), cfg);
    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"asset_generate_image","arguments":{"prompt":"offline test"}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"asset_provider_health","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"asset_gen","arguments":{"op":"generate_image","prompt":"offline mux"}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"asset_gen","arguments":{"op":"health"}}}"#,
    ]
    .join("\n")
        + "\n";
    let mut output = Vec::new();
    server.serve(Cursor::new(input.as_bytes()), &mut output).unwrap();
    let lines: Vec<&str> = std::str::from_utf8(&output).unwrap().lines().collect();
    assert_eq!(lines.len(), 5, "server must reply to all 5 requests");
    for idx in [1, 3] {
        let r = parse_json(lines[idx]).unwrap();
        assert_eq!(get(&r, &["result", "isError"]), &JsonValue::Bool(true));
        assert_eq!(
            get(&r, &["result", "structuredContent", "error", "kind"]).as_str(),
            Some("offline")
        );
    }
    for idx in [2, 4] {
        let r = parse_json(lines[idx]).unwrap();
        assert_eq!(get(&r, &["result", "isError"]), &JsonValue::Bool(false));
        assert_eq!(
            get(&r, &["result", "structuredContent", "ok"]),
            &JsonValue::Bool(true)
        );
    }
}

#[test]
fn oversized_source_path_is_rejected_with_invalid_params() {
    let out = scratch("asset-gen-oversized-src");
    let big_file = out.join("huge.png");
    let f = std::fs::File::create(&big_file).expect("create sparse test file");
    f.set_len(MAX_SOURCE_IMAGE_BYTES as u64 + 1)
        .expect("set sparse length");
    drop(f);

    let mut c = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[],
        Some(out.clone()),
        Some(default_mock_registry("mock")),
        true,
    );

    let (code, kind) = c.tool_rpc_error(
        TOOL_REMOVE_BG,
        json_obj(vec![("source_path", s("huge.png"))]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_api::mcp::INVALID_PARAMS, "invalid_params")
    );

    let (code, kind) = c.tool_rpc_error(
        TOOL_EDIT_IMAGE,
        json_obj(vec![
            ("source_path", s("huge.png")),
            ("prompt", s("brighten")),
        ]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_api::mcp::INVALID_PARAMS, "invalid_params")
    );

    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn multiplexed_asset_gen_dispatch_policy_and_validation() {
    let out = scratch("asset-gen-mux");
    let out_canon = foundation::path::canonicalize(&out).unwrap();
    let tiny_b64 = base64_encode(b"pixels");

    // 1. ReadOnly scope via multiplexed `asset_gen`.
    let mut ro = client_with_registry(
        &[PermissionScope::ReadOnly],
        &[],
        None,
        Some(default_mock_registry("mock")),
        true,
    );
    let (health, is_err) = ro.tool(TOOL_ASSET_GEN, json_obj(vec![("op", s("health"))]));
    assert!(!is_err, "health via asset_gen should succeed: {}", text(&health));
    assert_eq!(get(&health, &["ok"]), &JsonValue::Bool(true));

    let (status, is_err) = ro.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![("op", s("job_status")), ("job_id", s("missing"))]),
    );
    assert!(is_err);
    assert_eq!(get(&status, &["error", "kind"]).as_str(), Some("job_not_found"));

    for args in [
        json_obj(vec![("op", s("generate_image")), ("prompt", s("crate"))]),
        json_obj(vec![
            ("op", s("edit_image")),
            ("source_image_base64", s(&tiny_b64)),
            ("prompt", s("moss")),
        ]),
        json_obj(vec![
            ("op", s("image_to_3d")),
            ("source_image_base64", s(&tiny_b64)),
        ]),
        json_obj(vec![
            ("op", s("remove_bg")),
            ("source_image_base64", s(&tiny_b64)),
        ]),
        json_obj(vec![("op", s("cancel_job")), ("job_id", s("job-1"))]),
    ] {
        let (code, kind) = ro.tool_rpc_error(TOOL_ASSET_GEN, args);
        assert_eq!(
            (code, kind.as_str()),
            (agent_model::mcp::POLICY_DENIED, "policy_denied")
        );
    }

    // 2. `--deny asset_gen` blocks both multiplexed calls and direct aliases.
    let mut denied_all = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[TOOL_ASSET_GEN],
        None,
        Some(default_mock_registry("mock")),
        true,
    );
    for (tool, args) in [
        (TOOL_ASSET_GEN, json_obj(vec![("op", s("health"))])),
        (
            TOOL_ASSET_GEN,
            json_obj(vec![("op", s("generate_image")), ("prompt", s("crate"))]),
        ),
        (TOOL_PROVIDER_HEALTH, json_obj(vec![])),
        (TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", s("crate"))])),
    ] {
        let (code, kind) = denied_all.tool_rpc_error(tool, args);
        assert_eq!(
            (code, kind.as_str()),
            (agent_model::mcp::POLICY_DENIED, "policy_denied"),
            "expected --deny asset_gen to block {tool}"
        );
    }

    // 3. `--deny <alias>` blocks both direct alias and multiplexed `asset_gen` with that op,
    //    without blocking other ops.
    let mut denied_some = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[TOOL_GENERATE_IMAGE, TOOL_PROVIDER_HEALTH],
        None,
        Some(default_mock_registry("mock")),
        true,
    );
    for (tool, args) in [
        (
            TOOL_ASSET_GEN,
            json_obj(vec![("op", s("generate_image")), ("prompt", s("crate"))]),
        ),
        (TOOL_ASSET_GEN, json_obj(vec![("op", s("health"))])),
        (TOOL_GENERATE_IMAGE, json_obj(vec![("prompt", s("crate"))])),
        (TOOL_PROVIDER_HEALTH, json_obj(vec![])),
    ] {
        let (code, kind) = denied_some.tool_rpc_error(tool, args);
        assert_eq!(
            (code, kind.as_str()),
            (agent_model::mcp::POLICY_DENIED, "policy_denied"),
            "expected per-op deny to block {tool}"
        );
    }
    let (rm, is_err) = denied_some.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![
            ("op", s("remove_bg")),
            ("source_image_base64", s(&tiny_b64)),
        ]),
    );
    assert!(!is_err, "non-denied op should succeed: {}", text(&rm));

    // 4. Missing `--out` denies filesystem ops via `asset_gen`.
    let mut no_out = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[],
        None,
        Some(default_mock_registry("mock")),
        true,
    );
    let (code, kind) = no_out.tool_rpc_error(
        TOOL_ASSET_GEN,
        json_obj(vec![
            ("op", s("generate_image")),
            ("prompt", s("brick")),
            ("save_rel_path", s("out.png")),
        ]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_model::mcp::POLICY_DENIED, "policy_denied")
    );
    let (code, kind) = no_out.tool_rpc_error(
        TOOL_ASSET_GEN,
        json_obj(vec![("op", s("remove_bg")), ("source_path", s("in.png"))]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_model::mcp::POLICY_DENIED, "policy_denied")
    );

    // 5. Op validation and full workflow via `asset_gen`.
    let mut reg = AssetGenRegistry::with_offline_default();
    reg.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "mock_a".to_string(),
        display_name: "Mock A".to_string(),
        ..Default::default()
    })));
    reg.register(Box::new(DeterministicMockProvider::new(MockProviderConfig {
        provider_id: "mock_b".to_string(),
        display_name: "Mock B".to_string(),
        async_staged: true,
        async_steps: 2,
        ..Default::default()
    })));
    reg.set_active("mock_a").unwrap();

    let mut c = client_with_registry(
        &[PermissionScope::ReadOnly, PermissionScope::SceneMutate],
        &[],
        Some(out.clone()),
        Some(reg),
        true,
    );

    for bad_args in [
        json_obj(vec![]),
        json_obj(vec![("op", s(""))]),
        json_obj(vec![("op", JsonValue::Int(1))]),
        json_obj(vec![("op", s("nope"))]),
        JsonValue::Array(vec![]),
        json_obj(vec![
            ("op", s("generate_image")),
            ("prompt", s("ok")),
            ("bogus", JsonValue::Bool(true)),
        ]),
        json_obj(vec![
            ("op", s("health")),
            ("prompt", s("not allowed for health")),
        ]),
    ] {
        let (code, kind) = c.tool_rpc_error(TOOL_ASSET_GEN, bad_args);
        assert_eq!(
            (code, kind.as_str()),
            (agent_api::mcp::INVALID_PARAMS, "invalid_params")
        );
    }

    // Direct alias must still reject `op`.
    let (code, kind) = c.tool_rpc_error(
        TOOL_GENERATE_IMAGE,
        json_obj(vec![("op", s("generate_image")), ("prompt", s("ok"))]),
    );
    assert_eq!(
        (code, kind.as_str()),
        (agent_api::mcp::INVALID_PARAMS, "invalid_params")
    );

    // generate_image -> edit_image -> image_to_3d -> remove_bg -> job_status/cancel_job.
    let (generated, is_err) = c.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![
            ("op", s("generate_image")),
            ("prompt", s("basalt tile")),
            ("width", JsonValue::Int(32)),
            ("height", JsonValue::Int(32)),
            ("seed", JsonValue::Int(9)),
            ("save_rel_path", s("mux/basalt.png")),
        ]),
    );
    assert!(!is_err, "{}", text(&generated));
    let basalt_bytes = assert_saved_artifact_matches(
        &out_canon,
        &get(&generated, &["artifacts"]).as_array().unwrap()[0],
        "mux/basalt.png",
    );
    assert_valid_png_bytes(&basalt_bytes);

    let (edit, is_err) = c.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![
            ("op", s("edit_image")),
            ("source_path", s("mux/basalt.png")),
            ("prompt", s("wet surface")),
            ("strength", JsonValue::Float(0.4)),
            ("save_rel_path", s("mux/basalt_wet.png")),
        ]),
    );
    assert!(!is_err, "{}", text(&edit));
    let _ = assert_saved_artifact_matches(
        &out_canon,
        &get(&edit, &["artifacts"]).as_array().unwrap()[0],
        "mux/basalt_wet.png",
    );

    let (mesh, is_err) = c.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![
            ("op", s("image_to_3d")),
            ("source_path", s("mux/basalt_wet.png")),
            ("mesh_format", s("glb")),
            ("save_rel_path", s("mux/basalt.glb")),
        ]),
    );
    assert!(!is_err, "{}", text(&mesh));
    let glb_bytes = assert_saved_artifact_matches(
        &out_canon,
        &get(&mesh, &["artifacts"]).as_array().unwrap()[0],
        "mux/basalt.glb",
    );
    assert_valid_glb_bytes(&glb_bytes);

    let (rm, is_err) = c.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![
            ("op", s("remove_bg")),
            ("source_path", s("mux/basalt.png")),
            ("save_rel_path", s("mux/basalt_cutout.png")),
        ]),
    );
    assert!(!is_err, "{}", text(&rm));
    let cutout = assert_saved_artifact_matches(
        &out_canon,
        &get(&rm, &["artifacts"]).as_array().unwrap()[0],
        "mux/basalt_cutout.png",
    );
    assert_valid_png_bytes(&cutout);

    let (q, is_err) = c.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![
            ("op", s("generate_image")),
            ("prompt", s("cancel via mux")),
            ("provider_id", s("mock_b")),
        ]),
    );
    assert!(!is_err, "{}", text(&q));
    let q_id = get(&q, &["job_id"]).as_str().unwrap().to_string();
    let (st, is_err) = c.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![("op", s("job_status")), ("job_id", s(&q_id))]),
    );
    assert!(!is_err, "{}", text(&st));
    assert_eq!(get(&st, &["state"]).as_str(), Some("running"));

    let (cancelled, is_err) = c.tool(
        TOOL_ASSET_GEN,
        json_obj(vec![("op", s("cancel_job")), ("job_id", s(&q_id))]),
    );
    assert!(!is_err, "{}", text(&cancelled));
    assert_eq!(get(&cancelled, &["state"]).as_str(), Some("cancelled"));

    let _ = std::fs::remove_dir_all(&out);
}
