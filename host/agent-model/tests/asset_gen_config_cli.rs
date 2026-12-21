//! Integration tests for IW4-B: `asset_gen_config_cli`, `forge-model serve --mcp --asset-gen-config`,
//! and `inspect topic=asset_gen`.

mod common;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use agent_api::asset_gen::{FallbackPolicy, OFFLINE_PROVIDER_ID};
use agent_api::mcp::json_obj;
use agent_api::{JsonValue, parse_json};
use agent_model::asset_gen_config_cli::{
    AssetGenConfig, ENV_ASSET_GEN_CONFIG, ENV_ASSET_GEN_PROVIDER, MAX_CONFIG_BYTES,
    resolve_registry_with_env,
};
use agent_model::inspect::{InspectRequest, inspect, topic_names};
use agent_model::{BrepBackend, ModelSession, SessionConfig};
use common::{get, s, scratch, text};

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn write_file(path: &Path, contents: &str) -> PathBuf {
    std::fs::write(path, contents).expect("write test config");
    path.to_path_buf()
}

fn mock_config_json(id: &str, display_name: &str) -> String {
    format!(
        r#"{{
  "schema": 1,
  "active": "{id}",
  "fallback": "strict",
  "providers": [
    {{
      "id": "{id}",
      "display_name": "{display_name}",
      "kind": "mock"
    }},
    {{
      "id": "offline",
      "kind": "offline"
    }}
  ]
}}"#
    )
}

fn forge_model_bin() -> &'static str {
    env!("CARGO_BIN_EXE_forge-model")
}

#[test]
fn parses_all_seven_provider_kinds_without_spawning() {
    let raw = r#"{
      "schema": 1,
      "active": "mock_main",
      "fallback": "fallback_to_first_healthy",
      "providers": [
        { "id": "offline", "kind": "offline" },
        { "id": "mock_main", "display_name": "Mock Main", "kind": "mock" },
        {
          "id": "diff_http",
          "display_name": "Diffusers HTTP",
          "kind": "diffusers_http",
          "endpoint": "http://127.0.0.1:8001",
          "timeout_ms": 5000
        },
        {
          "id": "diff_sub",
          "kind": "diffusers_subprocess",
          "program": "/nonexistent/forge-diffusers-worker",
          "args": ["--mode", "json"],
          "timeout_ms": 8000
        },
        {
          "id": "ort_cli",
          "kind": "onnx_trt_cli",
          "program": "/nonexistent/ort-cli",
          "args": ["--fp16"],
          "work_dir": "/tmp",
          "timeout_ms": 7000
        },
        {
          "id": "ort_http",
          "kind": "onnx_trt_http",
          "endpoint": "http://[::1]:8002"
        },
        {
          "id": "comfy",
          "display_name": "Local Comfy",
          "kind": "comfyui",
          "endpoint": "http://127.0.0.1:8188",
          "timeout_ms": 12000,
          "workflow_templates": {
            "generate_image": "{\"1\":{\"class_type\":\"CLIPTextEncode\"}}"
          }
        }
      ]
    }"#;

    let cfg = AssetGenConfig::from_json_str(raw).expect("valid schema v1 config");
    assert_eq!(cfg.schema, 1);
    assert_eq!(cfg.active.as_deref(), Some("mock_main"));
    assert_eq!(cfg.fallback, FallbackPolicy::FallbackToFirstHealthy);
    assert_eq!(cfg.providers.len(), 7);

    let registry = cfg.build_registry().expect("build registry without spawning");
    assert_eq!(registry.active_provider_id(), Some("mock_main"));
    assert_eq!(
        registry.fallback_policy(),
        FallbackPolicy::FallbackToFirstHealthy
    );
    let ids: Vec<String> = registry.list_providers().into_iter().map(|p| p.id).collect();
    assert_eq!(
        ids,
        vec![
            "comfy",
            "diff_http",
            "diff_sub",
            "mock_main",
            "offline",
            "ort_cli",
            "ort_http",
        ]
    );
}

#[test]
fn rejects_invalid_fields_secrets_and_transports() {
    let cases = [
        ("bad json", "{not json"),
        ("non-object root", "[]"),
        ("missing schema", r#"{"providers":[]}"#),
        ("wrong schema", r#"{"schema":2,"providers":[]}"#),
        ("unknown top field", r#"{"schema":1,"extra":true,"providers":[]}"#),
        ("top secret field", r#"{"schema":1,"api_key":"sk-123","providers":[]}"#),
        ("top token field", r#"{"schema":1,"auth_token":"abc","providers":[]}"#),
        (
            "provider secret field",
            r#"{"schema":1,"providers":[{"id":"m","kind":"mock","secret":"nope"}]}"#,
        ),
        (
            "provider api_key field",
            r#"{"schema":1,"providers":[{"id":"m","kind":"mock","api_key":"sk-nope"}]}"#,
        ),
        (
            "provider unknown field",
            r#"{"schema":1,"providers":[{"id":"m","kind":"mock","bogus":1}]}"#,
        ),
        (
            "unknown kind",
            r#"{"schema":1,"providers":[{"id":"m","kind":"magic"}]}"#,
        ),
        (
            "unknown fallback",
            r#"{"schema":1,"fallback":"yolo","providers":[]}"#,
        ),
        (
            "blank id",
            r#"{"schema":1,"providers":[{"id":"   ","kind":"mock"}]}"#,
        ),
        (
            "duplicate id",
            r#"{"schema":1,"providers":[{"id":"m","kind":"mock"},{"id":"m","kind":"mock"}]}"#,
        ),
        (
            "active missing",
            r#"{"schema":1,"active":"ghost","providers":[{"id":"m","kind":"mock"}]}"#,
        ),
        (
            "offline wrong id",
            r#"{"schema":1,"providers":[{"id":"my_off","kind":"offline"}]}"#,
        ),
        (
            "http missing endpoint",
            r#"{"schema":1,"providers":[{"id":"d","kind":"diffusers_http"}]}"#,
        ),
        (
            "comfy bad url",
            r#"{"schema":1,"providers":[{"id":"c","kind":"comfyui","endpoint":"https://example.com"}]}"#,
        ),
        (
            "subprocess missing program",
            r#"{"schema":1,"providers":[{"id":"d","kind":"diffusers_subprocess"}]}"#,
        ),
        (
            "cli missing program",
            r#"{"schema":1,"providers":[{"id":"o","kind":"onnx_trt_cli"}]}"#,
        ),
        (
            "zero timeout",
            r#"{"schema":1,"providers":[{"id":"m","kind":"mock","timeout_ms":0}]}"#,
        ),
        (
            "unknown workflow op",
            r#"{"schema":1,"providers":[{"id":"c","kind":"comfyui","endpoint":"http://127.0.0.1:8188","workflow_templates":{"bogus":"{}"}}]}"#,
        ),
    ];

    for (label, raw) in cases {
        let err = AssetGenConfig::from_json_str(raw)
            .expect_err(&format!("case `{label}` should fail closed"));
        assert!(!err.contains('\n'), "error for `{label}` must be one line: {err}");
    }
}

#[test]
fn rejects_symlinks_directories_missing_and_oversized_files() {
    let dir = scratch("cfg-files");
    let valid_path = write_file(&dir.join("valid.json"), &mock_config_json("m", "M"));

    // Positive control: the regular file itself loads on every platform.
    AssetGenConfig::from_path(&valid_path).expect("valid config file must load");

    // Directory rejected.
    let err = AssetGenConfig::from_path(&dir).expect_err("directory must fail");
    assert!(err.contains("regular file"), "unexpected err: {err}");

    // Missing file rejected.
    let err = AssetGenConfig::from_path(&dir.join("missing.json")).expect_err("missing must fail");
    assert!(err.contains("cannot read"), "unexpected err: {err}");

    // Symlink rejected.
    #[cfg(unix)]
    {
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&valid_path, &link).expect("create symlink");
        let err = AssetGenConfig::from_path(&link).expect_err("symlink must fail");
        assert!(err.contains("symlink"), "unexpected err: {err}");
    }

    // Oversized file (> 256 KiB) rejected.
    let oversized_path = dir.join("big.json");
    let padding = " ".repeat(MAX_CONFIG_BYTES + 1);
    std::fs::write(&oversized_path, padding).expect("write oversized file");
    let err = AssetGenConfig::from_path(&oversized_path).expect_err("oversized must fail");
    assert!(err.contains("maximum size"), "unexpected err: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn precedence_cli_over_env_over_offline_and_provider_override() {
    let dir = scratch("cfg-prec");
    let cli_cfg = write_file(&dir.join("cli.json"), &mock_config_json("cli_mock", "CLI"));
    let env_cfg = write_file(&dir.join("env.json"), &mock_config_json("env_mock", "ENV"));

    // 1. Neither CLI nor env -> offline default.
    let reg = resolve_registry_with_env(None, |_| None).expect("default offline");
    assert_eq!(reg.active_provider_id(), Some(OFFLINE_PROVIDER_ID));

    // 2. Env only -> loads env config.
    let mut env = BTreeMap::new();
    env.insert(
        ENV_ASSET_GEN_CONFIG.to_owned(),
        env_cfg.display().to_string(),
    );
    let reg = resolve_registry_with_env(None, |k| env.get(k).cloned()).expect("env config");
    assert_eq!(reg.active_provider_id(), Some("env_mock"));

    // 3. CLI overrides env even when env points to a missing file.
    env.insert(
        ENV_ASSET_GEN_CONFIG.to_owned(),
        dir.join("does_not_exist.json").display().to_string(),
    );
    let reg =
        resolve_registry_with_env(Some(&cli_cfg), |k| env.get(k).cloned()).expect("cli wins");
    assert_eq!(reg.active_provider_id(), Some("cli_mock"));

    // 4. FORGE_ASSET_GEN_PROVIDER overrides active provider.
    env.insert(
        ENV_ASSET_GEN_CONFIG.to_owned(),
        env_cfg.display().to_string(),
    );
    env.insert(ENV_ASSET_GEN_PROVIDER.to_owned(), "offline".to_owned());
    let reg = resolve_registry_with_env(None, |k| env.get(k).cloned()).expect("override offline");
    assert_eq!(reg.active_provider_id(), Some("offline"));

    // 5. Unknown FORGE_ASSET_GEN_PROVIDER fails closed.
    env.insert(ENV_ASSET_GEN_PROVIDER.to_owned(), "missing_prov".to_owned());
    let err = resolve_registry_with_env(None, |k| env.get(k).cloned())
        .err()
        .expect("unknown override must fail");
    assert!(err.contains(ENV_ASSET_GEN_PROVIDER), "unexpected err: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_bad_config_exits_two_with_one_line_stderr() {
    let dir = scratch("cli-bad");
    let secret_cfg = write_file(
        &dir.join("secret.json"),
        r#"{"schema":1,"api_key":"sk-123","providers":[]}"#,
    );
    let bad_json = write_file(&dir.join("bad.json"), "{oops");
    let missing = dir.join("missing.json");

    for path in [&secret_cfg, &bad_json, &missing] {
        let out = Command::new(forge_model_bin())
            .args([
                "serve",
                "--mcp",
                "--asset-gen-config",
                path.to_str().unwrap(),
            ])
            .stdin(Stdio::null())
            .output()
            .expect("run forge-model");
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {}",
            path.display()
        );
        assert!(out.stdout.is_empty(), "server must not write stdout on error");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines.len(), 1, "expected one-line stderr, got: {stderr:?}");
        assert!(
            lines[0].starts_with("forge-model: "),
            "unexpected stderr line: {}",
            lines[0]
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn real_binary_serve_mcp_with_mock_config_list_and_generate() {
    let dir = scratch("cli-mcp");
    let out_dir = dir.join("out");
    std::fs::create_dir_all(&out_dir).expect("create out dir");
    let cfg_path = write_file(&dir.join("mock.json"), &mock_config_json("cfg_mock", "Cfg Mock"));

    let reqs = [
        json_obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", JsonValue::Int(1)),
            ("method", s("initialize")),
            ("params", json_obj(vec![("protocolVersion", s("2025-06-18"))])),
        ]),
        json_obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", JsonValue::Int(2)),
            ("method", s("tools/call")),
            (
                "params",
                json_obj(vec![
                    ("name", s("asset_gen")),
                    ("arguments", json_obj(vec![("op", s("health"))])),
                ]),
            ),
        ]),
        json_obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", JsonValue::Int(3)),
            ("method", s("tools/call")),
            (
                "params",
                json_obj(vec![
                    ("name", s("asset_gen")),
                    (
                        "arguments",
                        json_obj(vec![
                            ("op", s("generate_image")),
                            ("prompt", s("brushed steel panel")),
                            ("width", JsonValue::Int(32)),
                            ("height", JsonValue::Int(32)),
                            ("seed", JsonValue::Int(9)),
                            ("save_rel_path", s("tex/steel.png")),
                        ]),
                    ),
                ]),
            ),
        ]),
    ];

    let mut child = Command::new(forge_model_bin())
        .args([
            "serve",
            "--mcp",
            "--asset-gen-config",
            cfg_path.to_str().unwrap(),
            "--grant",
            "read_only,scene_mutate",
            "--out",
            out_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn forge-model serve");

    {
        let mut stdin = child.stdin.take().expect("stdin");
        for req in &reqs {
            writeln!(stdin, "{}", text(req)).expect("write rpc line");
        }
    }

    let output = child.wait_with_output().expect("wait forge-model");
    assert!(
        output.status.success(),
        "forge-model exited {:?}, stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let replies: Vec<JsonValue> = stdout
        .lines()
        .map(|l| parse_json(l).expect("valid json reply"))
        .collect();
    assert_eq!(replies.len(), 3, "expected 3 replies, got: {stdout}");

    // 1. initialize succeeded.
    assert!(replies[0].get("result").is_some());

    // 2. health lists configured providers and active mock provider.
    let health = get(&replies[1], &["result", "structuredContent"]);
    assert_eq!(get(&replies[1], &["result", "isError"]), &JsonValue::Bool(false));
    assert_eq!(get(health, &["active_provider_id"]).as_str(), Some("cfg_mock"));
    assert_eq!(get(health, &["fallback_policy"]).as_str(), Some("strict"));
    let provider_ids: Vec<&str> = get(health, &["providers"])
        .as_array()
        .unwrap()
        .iter()
        .map(|p| get(p, &["id"]).as_str().unwrap())
        .collect();
    assert_eq!(provider_ids, vec!["cfg_mock", "offline"]);

    // 3. generate_image succeeded and wrote valid PNG matching sha256_hex.
    let gen_resp = get(&replies[2], &["result", "structuredContent"]);
    assert_eq!(get(&replies[2], &["result", "isError"]), &JsonValue::Bool(false));
    assert_eq!(get(gen_resp, &["provider_id"]).as_str(), Some("cfg_mock"));
    assert_eq!(get(gen_resp, &["state"]).as_str(), Some("succeeded"));
    let art = &get(gen_resp, &["artifacts"]).as_array().unwrap()[0];
    let saved_path = PathBuf::from(get(art, &["saved_path"]).as_str().unwrap());
    let bytes = std::fs::read(&saved_path).expect("read generated png");
    assert_eq!(&bytes[0..8], PNG_MAGIC);
    let expected_sha = foundation::sha256::sha256_hex(&bytes);
    assert_eq!(get(art, &["sha256_hex"]).as_str(), Some(expected_sha.as_str()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn real_binary_env_config_and_provider_override() {
    let dir = scratch("cli-env");
    let cfg_path = write_file(&dir.join("env.json"), &mock_config_json("env_mock", "Env Mock"));

    let reqs = [
        json_obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", JsonValue::Int(1)),
            ("method", s("initialize")),
            ("params", json_obj(vec![("protocolVersion", s("2025-06-18"))])),
        ]),
        json_obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", JsonValue::Int(2)),
            ("method", s("tools/call")),
            (
                "params",
                json_obj(vec![
                    ("name", s("asset_gen")),
                    ("arguments", json_obj(vec![("op", s("health"))])),
                ]),
            ),
        ]),
    ];

    let mut child = Command::new(forge_model_bin())
        .args(["serve", "--mcp"])
        .env(ENV_ASSET_GEN_CONFIG, &cfg_path)
        .env(ENV_ASSET_GEN_PROVIDER, "offline")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn forge-model with env");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        for req in &reqs {
            writeln!(stdin, "{}", text(req)).expect("write rpc line");
        }
    }
    let output = child.wait_with_output().expect("wait forge-model");
    assert!(output.status.success());
    let replies: Vec<JsonValue> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|l| parse_json(l).unwrap())
        .collect();
    let health = get(&replies[1], &["result", "structuredContent"]);
    assert_eq!(get(health, &["active_provider_id"]).as_str(), Some("offline"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inspect_topic_asset_gen_documents_ops_aliases_scopes_out_and_config() {
    assert!(
        topic_names().iter().any(|t| t == "asset_gen"),
        "missing asset_gen topic in TOPICS"
    );
    let session = ModelSession::new(SessionConfig {
        brep_backend: BrepBackend::Faceted,
        ..SessionConfig::default()
    });
    let res = inspect(
        &session,
        &InspectRequest {
            topic: Some("asset_gen".to_owned()),
            ..InspectRequest::default()
        },
    )
    .expect("inspect topic=asset_gen");
    assert_eq!(get(&res, &["topic"]).as_str(), Some("asset_gen"));
    let doc = get(&res, &["doc"]).as_str().expect("doc string");
    for needle in [
        "generate_image",
        "edit_image",
        "image_to_3d",
        "remove_bg",
        "job_status",
        "cancel_job",
        "health",
        "asset_generate_image",
        "asset_edit_image",
        "asset_image_to_3d",
        "asset_remove_bg",
        "asset_job_status",
        "asset_cancel_job",
        "asset_provider_health",
        "read_only",
        "scene_mutate",
        "--out",
        "save_rel_path",
        "--asset-gen-config",
        "FORGE_ASSET_GEN_CONFIG",
        "FORGE_ASSET_GEN_PROVIDER",
        "diffusers_http",
        "diffusers_subprocess",
        "onnx_trt_cli",
        "onnx_trt_http",
        "comfyui",
    ] {
        assert!(doc.contains(needle), "topic doc missing `{needle}`: {doc}");
    }
}
