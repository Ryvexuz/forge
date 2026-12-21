use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_api::asset_gen::{
    ASSET_GEN_CONFIG_SCHEMA, AssetGenConfig, AssetGenErrorKind, AssetGenHealthState,
    AssetGenJobState, ENV_ASSET_GEN_CONFIG, ENV_ASSET_GEN_PROVIDER, FallbackPolicy,
    GenerateImageRequest, MAX_CONFIG_FILE_BYTES, OFFLINE_PROVIDER_ID, ProfileKind, ProviderProfile,
    fallback_policy_as_str, load_from_env, parse_fallback_policy,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "forge-agent-api-cfg-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn full_all_kinds_config() -> AssetGenConfig {
    let mut templates = BTreeMap::new();
    templates.insert(
        "generate_image".to_owned(),
        r#"{"1":{"inputs":{"text":"{{prompt}}","width":{{width}},"height":{{height}}}}}"#
            .to_owned(),
    );
    templates.insert(
        "remove_bg".to_owned(),
        r#"{"2":{"inputs":{"image":"{{source_image_base64}}"}}}"#.to_owned(),
    );

    let mut diff_http = ProviderProfile::diffusers_http(
        "diff_http",
        "Local Diffusers HTTP",
        "http://127.0.0.1:8000",
    );
    diff_http.timeout_ms = Some(15_000);

    let mut diff_sub = ProviderProfile::diffusers_subprocess(
        "diff_sub",
        "Local Diffusers Worker",
        "/usr/bin/python3",
        vec!["worker.py".to_owned(), "--stdio".to_owned()],
    );
    diff_sub.timeout_ms = Some(30_000);

    let mut onnx_cli = ProviderProfile::onnx_trt_cli(
        "onnx_cli",
        "ONNX TensorRT CLI",
        "/usr/local/bin/onnx_runner",
        vec!["--fp16".to_owned()],
        Some(PathBuf::from("/tmp/onnx-work")),
    );
    onnx_cli.timeout_ms = Some(25_000);

    let mut onnx_http = ProviderProfile::onnx_trt_http(
        "onnx_http",
        "ONNX TensorRT HTTP",
        "http://[::1]:9000",
    );
    onnx_http.timeout_ms = Some(12_000);

    let mut comfy = ProviderProfile::comfyui(
        "comfy_local",
        "Local ComfyUI",
        "http://localhost:8188",
        templates,
    );
    comfy.timeout_ms = Some(60_000);

    AssetGenConfig {
        schema: ASSET_GEN_CONFIG_SCHEMA,
        active: Some("mock_primary".to_owned()),
        fallback: FallbackPolicy::FallbackToFirstHealthy,
        providers: vec![
            ProviderProfile::offline(OFFLINE_PROVIDER_ID, "Offline Fallback"),
            ProviderProfile::mock("mock_primary", "Deterministic Mock"),
            diff_http,
            diff_sub,
            onnx_cli,
            onnx_http,
            comfy,
        ],
    }
}

fn sample_generate_request() -> GenerateImageRequest {
    GenerateImageRequest {
        prompt: "studio hero prop".to_owned(),
        width: 64,
        height: 64,
        seed: Some(7),
        ..GenerateImageRequest::default()
    }
}

#[test]
fn round_trip_json_all_seven_profile_kinds() {
    let expected_names = [
        (ProfileKind::Offline, "offline"),
        (ProfileKind::Mock, "mock"),
        (ProfileKind::DiffusersHttp, "diffusers_http"),
        (ProfileKind::DiffusersSubprocess, "diffusers_subprocess"),
        (ProfileKind::OnnxTrtCli, "onnx_trt_cli"),
        (ProfileKind::OnnxTrtHttp, "onnx_trt_http"),
        (ProfileKind::ComfyUi, "comfyui"),
    ];
    assert_eq!(ProfileKind::ALL.len(), expected_names.len());
    for (kind, name) in expected_names {
        assert_eq!(kind.as_str(), name);
        assert_eq!(kind.to_string(), name);
        assert_eq!(ProfileKind::from_name(name), Some(kind));
        assert_eq!(name.parse::<ProfileKind>().unwrap(), kind);
    }

    for policy in [
        FallbackPolicy::Strict,
        FallbackPolicy::FallbackToOffline,
        FallbackPolicy::FallbackToFirstHealthy,
    ] {
        let s = fallback_policy_as_str(policy);
        assert_eq!(parse_fallback_policy(s).unwrap(), policy);
    }

    let original = full_all_kinds_config();
    let canonical = original.to_json().expect("serialize canonical json");
    let pretty = original.to_json_pretty().expect("serialize pretty json");

    let parsed_canonical =
        AssetGenConfig::from_json_str(&canonical).expect("parse canonical round-trip");
    let parsed_pretty = AssetGenConfig::from_json_str(&pretty).expect("parse pretty round-trip");

    assert_eq!(parsed_canonical, original);
    assert_eq!(parsed_pretty, original);
    assert_eq!(parsed_canonical.to_json().unwrap(), canonical);
}

#[test]
fn rejects_unknown_fields_and_invalid_schema_values() {
    let top_level_unknown = r#"{
        "schema": 1,
        "active": null,
        "fallback": "strict",
        "providers": [],
        "extra_field": true
    }"#;
    let err = AssetGenConfig::from_json_str(top_level_unknown).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("unknown field 'extra_field'"));

    let profile_unknown = r#"{
        "schema": 1,
        "providers": [
            {
                "id": "m1",
                "display_name": "Mock",
                "kind": "mock",
                "unexpected_knob": 42
            }
        ]
    }"#;
    let err = AssetGenConfig::from_json_str(profile_unknown).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("unknown field 'unexpected_knob'"));

    let unknown_kind = r#"{
        "schema": 1,
        "providers": [{"id": "x", "display_name": "X", "kind": "cloud_magic"}]
    }"#;
    let err = AssetGenConfig::from_json_str(unknown_kind).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("unknown provider profile kind"));

    let bad_schema = r#"{"schema": 2, "providers": []}"#;
    let err = AssetGenConfig::from_json_str(bad_schema).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("schema"));

    let bad_fallback = r#"{"schema": 1, "fallback": "yolo", "providers": []}"#;
    let err = AssetGenConfig::from_json_str(bad_fallback).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("unknown fallback policy"));

    let bad_template_op = r#"{
        "schema": 1,
        "providers": [{
            "id": "c1",
            "display_name": "Comfy",
            "kind": "comfyui",
            "endpoint": "http://127.0.0.1:8188",
            "workflow_templates": {
                "generate_video": "{}"
            }
        }]
    }"#;
    let err = AssetGenConfig::from_json_str(bad_template_op).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("unknown workflow_templates operation"));
}

#[test]
fn rejects_secret_and_api_key_fields_everywhere_without_leaking_values() {
    let secret_sentinel = "SUPER_SECRET_DO_NOT_LOG_9911";
    let forbidden_keys = [
        "api_key",
        "API_KEY",
        "x-api-key",
        "token",
        "auth_token",
        "secret",
        "client_secret",
        "password",
        "authorization",
        "Authorization",
        "bearer",
        "private_key",
        "credentials",
    ];

    for key in forbidden_keys {
        // Top-level secret field.
        let top_json = format!(
            r#"{{"schema": 1, "{key}": "{secret_sentinel}", "providers": []}}"#
        );
        let err = AssetGenConfig::from_json_str(&top_json).unwrap_err();
        assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
        assert!(
            err.message.to_ascii_lowercase().contains("secret")
                && err.message.to_ascii_lowercase().contains("disallowed"),
            "expected disallowed secret message for top-level '{key}', got: {}",
            err.message
        );
        assert!(
            !err.message.contains(secret_sentinel),
            "secret value must never appear in error message for '{key}'"
        );

        // Provider-level secret field.
        let profile_json = format!(
            r#"{{
                "schema": 1,
                "providers": [{{
                    "id": "diff",
                    "display_name": "Diffusers",
                    "kind": "diffusers_http",
                    "endpoint": "http://127.0.0.1:8000",
                    "{key}": "{secret_sentinel}"
                }}]
            }}"#
        );
        let err = AssetGenConfig::from_json_str(&profile_json).unwrap_err();
        assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
        assert!(
            err.message.to_ascii_lowercase().contains("secret")
                && err.message.to_ascii_lowercase().contains("disallowed"),
            "expected disallowed secret message for profile '{key}', got: {}",
            err.message
        );
        assert!(!err.message.contains(secret_sentinel));
    }

    // Nested secret inside an extra sub-object still hits the secrets policy first.
    let nested_json = format!(
        r#"{{
            "schema": 1,
            "providers": [{{
                "id": "diff",
                "display_name": "Diffusers",
                "kind": "diffusers_http",
                "endpoint": "http://127.0.0.1:8000",
                "headers": {{"Authorization": "Bearer {secret_sentinel}"}}
            }}]
        }}"#
    );
    let err = AssetGenConfig::from_json_str(&nested_json).unwrap_err();
    assert!(err.message.to_ascii_lowercase().contains("secret"));
    assert!(!err.message.contains(secret_sentinel));
}

#[test]
fn rejects_duplicate_empty_ids_and_invalid_active() {
    let empty_id = r#"{
        "schema": 1,
        "providers": [{"id": "", "display_name": "Bad", "kind": "mock"}]
    }"#;
    let err = AssetGenConfig::from_json_str(empty_id).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("provider id"));

    let whitespace_id = r#"{
        "schema": 1,
        "providers": [{"id": "bad id", "display_name": "Bad", "kind": "mock"}]
    }"#;
    let err = AssetGenConfig::from_json_str(whitespace_id).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);

    let duplicate_ids = r#"{
        "schema": 1,
        "providers": [
            {"id": "dup", "display_name": "One", "kind": "mock"},
            {"id": "dup", "display_name": "Two", "kind": "offline"}
        ]
    }"#;
    let err = AssetGenConfig::from_json_str(duplicate_ids).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("duplicate provider id 'dup'"));

    let unlisted_active = r#"{
        "schema": 1,
        "active": "missing_provider",
        "providers": [
            {"id": "mock_a", "display_name": "Mock A", "kind": "mock"}
        ]
    }"#;
    let err = AssetGenConfig::from_json_str(unlisted_active).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("missing_provider"));

    // Even "offline" must be listed in `providers` when specified as `active`.
    let unlisted_offline_active = r#"{
        "schema": 1,
        "active": "offline",
        "providers": []
    }"#;
    let err = AssetGenConfig::from_json_str(unlisted_offline_active).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("offline"));
}

#[test]
fn rejects_invalid_endpoints_and_mismatched_transport_fields() {
    for bad_endpoint in [
        "https://127.0.0.1:8000",
        "http://user:pass@127.0.0.1:8000",
        "ftp://127.0.0.1:8000",
        "http://127.0.0.1:0",
        "http://127.0.0.1:8000/bad path",
    ] {
        let json = format!(
            r#"{{
                "schema": 1,
                "providers": [{{
                    "id": "bad_http",
                    "display_name": "Bad HTTP",
                    "kind": "diffusers_http",
                    "endpoint": "{bad_endpoint}"
                }}]
            }}"#
        );
        let err = AssetGenConfig::from_json_str(&json).unwrap_err();
        assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    }

    // Missing required endpoint on HTTP kind.
    let missing_endpoint = r#"{
        "schema": 1,
        "providers": [{"id": "d", "display_name": "D", "kind": "onnx_trt_http"}]
    }"#;
    assert!(AssetGenConfig::from_json_str(missing_endpoint).is_err());

    // Missing required program on subprocess/CLI kind.
    let missing_program = r#"{
        "schema": 1,
        "providers": [{"id": "s", "display_name": "S", "kind": "diffusers_subprocess"}]
    }"#;
    assert!(AssetGenConfig::from_json_str(missing_program).is_err());

    // Zero timeout rejected.
    let zero_timeout = r#"{
        "schema": 1,
        "providers": [{
            "id": "m",
            "display_name": "M",
            "kind": "mock",
            "timeout_ms": 0
        }]
    }"#;
    assert!(AssetGenConfig::from_json_str(zero_timeout).is_err());

    // Disallowed transport field for kind (e.g. work_dir on diffusers_subprocess).
    let wrong_field = r#"{
        "schema": 1,
        "providers": [{
            "id": "s",
            "display_name": "S",
            "kind": "diffusers_subprocess",
            "program": "/bin/echo",
            "work_dir": "/tmp"
        }]
    }"#;
    assert!(AssetGenConfig::from_json_str(wrong_field).is_err());
}

#[test]
fn from_path_enforces_regular_file_symlink_refusal_and_size_cap() {
    let dir = TempDirGuard::new("from-path");
    let valid_path = dir.path().join("providers.json");
    let cfg = full_all_kinds_config();
    fs::write(&valid_path, cfg.to_json_pretty().unwrap()).expect("write valid config");

    // Valid regular file succeeds.
    let loaded = AssetGenConfig::from_path(&valid_path).expect("load regular file");
    assert_eq!(loaded, cfg);

    // Directory is refused (not a regular file).
    let err = AssetGenConfig::from_path(dir.path()).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("regular file"));

    // Symlink to a valid file is refused via symlink_metadata.
    #[cfg(unix)]
    {
        let link_path = dir.path().join("providers-link.json");
        std::os::unix::fs::symlink(&valid_path, &link_path).expect("create symlink");
        let err = AssetGenConfig::from_path(&link_path).unwrap_err();
        assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
        assert!(
            err.message.to_ascii_lowercase().contains("symlink"),
            "expected symlink refusal error, got: {}",
            err.message
        );
    }

    // File > 256 KiB is refused.
    let oversized_path = dir.path().join("oversized.json");
    let padding = " ".repeat((MAX_CONFIG_FILE_BYTES as usize) + 64);
    let oversized_json = format!(r#"{{"schema":1,"providers":[]}}{padding}"#);
    assert!(oversized_json.len() as u64 > MAX_CONFIG_FILE_BYTES);
    fs::write(&oversized_path, &oversized_json).expect("write oversized file");

    let err = AssetGenConfig::from_path(&oversized_path).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("256 KiB"));

    // Direct from_json_str also rejects > 256 KiB payloads.
    let err = AssetGenConfig::from_json_str(&oversized_json).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("256 KiB"));
}

#[test]
fn load_from_env_uses_injected_getter_and_validates_active_override() {
    // Unset config env var returns Ok(None).
    let none = load_from_env(|_| None).expect("unset env should succeed with None");
    assert!(none.is_none());

    // Blank config env var returns Ok(None).
    let blank = load_from_env(|k| (k == ENV_ASSET_GEN_CONFIG).then(|| "   ".to_owned()))
        .expect("blank env should succeed with None");
    assert!(blank.is_none());

    let dir = TempDirGuard::new("env-loader");
    let cfg_path = dir.path().join("asset_gen.json");
    let cfg = AssetGenConfig {
        schema: ASSET_GEN_CONFIG_SCHEMA,
        active: Some("mock_a".to_owned()),
        fallback: FallbackPolicy::Strict,
        providers: vec![
            ProviderProfile::offline(OFFLINE_PROVIDER_ID, "Offline Fallback"),
            ProviderProfile::mock("mock_a", "Mock A"),
            ProviderProfile::mock("mock_b", "Mock B"),
        ],
    };
    fs::write(&cfg_path, cfg.to_json().unwrap()).expect("write env config");
    let path_str = cfg_path.to_string_lossy().into_owned();

    // Config path only keeps file's active provider.
    let loaded = load_from_env(|k| match k {
        ENV_ASSET_GEN_CONFIG => Some(path_str.clone()),
        _ => None,
    })
    .expect("load config from env")
    .expect("expected Some(config)");
    assert_eq!(loaded.active.as_deref(), Some("mock_a"));

    // Active override switches active to another listed provider.
    let overridden = load_from_env(|k| match k {
        ENV_ASSET_GEN_CONFIG => Some(path_str.clone()),
        ENV_ASSET_GEN_PROVIDER => Some("mock_b".to_owned()),
        _ => None,
    })
    .expect("load config with active override")
    .expect("expected Some(config)");
    assert_eq!(overridden.active.as_deref(), Some("mock_b"));

    // Active override naming an unlisted provider fails closed.
    let err = load_from_env(|k| match k {
        ENV_ASSET_GEN_CONFIG => Some(path_str.clone()),
        ENV_ASSET_GEN_PROVIDER => Some("nonexistent".to_owned()),
        _ => None,
    })
    .unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
    assert!(err.message.contains("nonexistent"));

    // Blank active override fails closed.
    let err = load_from_env(|k| match k {
        ENV_ASSET_GEN_CONFIG => Some(path_str.clone()),
        ENV_ASSET_GEN_PROVIDER => Some(" ".to_owned()),
        _ => None,
    })
    .unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::InvalidRequest);
}

#[test]
fn build_registry_constructs_usable_providers_without_spawning_or_connecting() {
    let dir = TempDirGuard::new("no-spawn");
    let sentinel = dir.path().join("spawned.sentinel");

    // Prepare a real executable script that creates `sentinel` if ever invoked.
    #[cfg(unix)]
    let program_path = {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.path().join("trap_worker.sh");
        let body = format!(
            "#!/bin/sh\necho spawned > \"{}\"\n",
            sentinel.display()
        );
        fs::write(&script, body).expect("write trap script");
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod trap script");
        script.to_string_lossy().into_owned()
    };
    #[cfg(not(unix))]
    let program_path = "nonexistent_trap_worker_exe".to_owned();

    // Bind a loopback TCP listener that flags if any client connects during build_registry().
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    listener
        .set_nonblocking(true)
        .expect("set listener nonblocking");
    let port = listener.local_addr().unwrap().port();
    let connected = Arc::new(AtomicBool::new(false));
    let connected_bg = Arc::clone(&connected);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            if listener.accept().is_ok() {
                connected_bg.store(true, Ordering::Release);
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
    });

    let endpoint = format!("http://127.0.0.1:{port}");
    let mut templates = BTreeMap::new();
    templates.insert(
        "generate_image".to_owned(),
        r#"{"1":{"inputs":{"text":"{{prompt}}"}}}"#.to_owned(),
    );

    let cfg = AssetGenConfig {
        schema: ASSET_GEN_CONFIG_SCHEMA,
        active: Some("mock_main".to_owned()),
        fallback: FallbackPolicy::FallbackToFirstHealthy,
        providers: vec![
            ProviderProfile::offline(OFFLINE_PROVIDER_ID, "Offline Fallback"),
            ProviderProfile::offline("offline_custom", "Custom Offline"),
            ProviderProfile::mock("mock_main", "Mock Primary"),
            ProviderProfile::diffusers_http("diff_http", "Diffusers HTTP", &endpoint),
            ProviderProfile::diffusers_subprocess(
                "diff_sub",
                "Diffusers Sub",
                &program_path,
                vec!["--flag".to_owned()],
            ),
            ProviderProfile::onnx_trt_cli(
                "onnx_cli",
                "ONNX CLI",
                &program_path,
                vec!["--cli".to_owned()],
                Some(dir.path().to_path_buf()),
            ),
            ProviderProfile::onnx_trt_http("onnx_http", "ONNX HTTP", &endpoint),
            ProviderProfile::comfyui("comfy", "ComfyUI", &endpoint, templates),
        ],
    };

    let mut registry = cfg.build_registry().expect("build registry");

    // Allow a brief window for any accidental spawn/connect to show up, then stop listener.
    thread::sleep(Duration::from_millis(30));
    stop.store(true, Ordering::Release);
    let _ = handle.join();

    assert!(
        !sentinel.exists(),
        "build_registry must never spawn subprocess/CLI programs at load time"
    );
    assert!(
        !connected.load(Ordering::Acquire),
        "build_registry must never open network sockets at load time"
    );

    // Verify metadata, active selection, fallback policy, and capabilities.
    assert_eq!(registry.active_provider_id(), Some("mock_main"));
    assert_eq!(
        registry.fallback_policy(),
        FallbackPolicy::FallbackToFirstHealthy
    );

    let listed = registry.list_providers();
    assert_eq!(listed.len(), 8);
    let by_id: BTreeMap<_, _> = listed.into_iter().map(|info| (info.id.clone(), info)).collect();
    assert_eq!(by_id["offline"].kind, "offline");
    assert_eq!(by_id["offline_custom"].kind, "offline");
    assert_eq!(by_id["offline_custom"].display_name, "Custom Offline");
    assert_eq!(by_id["mock_main"].kind, "mock");
    assert_eq!(by_id["diff_http"].endpoint.as_deref(), Some(endpoint.as_str()));
    assert_eq!(by_id["diff_sub"].endpoint.as_deref(), Some(program_path.as_str()));
    assert_eq!(by_id["onnx_cli"].endpoint.as_deref(), Some(program_path.as_str()));
    assert_eq!(by_id["onnx_http"].endpoint.as_deref(), Some(endpoint.as_str()));
    assert_eq!(by_id["comfy"].kind, "comfyui");
    assert!(by_id["comfy"].capabilities.generate_image);
    assert!(!by_id["comfy"].capabilities.edit_image);

    // Mock provider works end-to-end through the built registry.
    assert_eq!(
        registry.health_check(Some("mock_main")).state,
        AssetGenHealthState::Healthy
    );
    let resp = registry
        .generate_image(&sample_generate_request())
        .expect("generate via mock_main");
    assert_eq!(resp.provider_id, "mock_main");
    assert_eq!(resp.state, AssetGenJobState::Succeeded);
    assert!(!resp.artifacts.is_empty());

    // Custom offline provider reports Offline health and returns Offline error under Strict.
    registry.set_fallback_policy(FallbackPolicy::Strict);
    registry.set_active("offline_custom").expect("activate custom offline");
    assert_eq!(
        registry.health_check(Some("offline_custom")).state,
        AssetGenHealthState::Offline
    );
    let err = registry
        .generate_image(&sample_generate_request())
        .unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::Offline);
    assert_eq!(err.provider_id.as_deref(), Some("offline_custom"));
}

#[test]
fn offline_default_config_builds_offline_registry() {
    let cfg = AssetGenConfig::default();
    assert_eq!(cfg.schema, ASSET_GEN_CONFIG_SCHEMA);
    assert_eq!(cfg.active.as_deref(), Some(OFFLINE_PROVIDER_ID));
    assert_eq!(cfg.fallback, FallbackPolicy::FallbackToOffline);

    let mut reg = cfg.build_registry().expect("build offline default registry");
    assert_eq!(reg.active_provider_id(), Some(OFFLINE_PROVIDER_ID));
    assert_eq!(
        reg.health_check(None).state,
        AssetGenHealthState::Offline
    );
    let err = reg.generate_image(&sample_generate_request()).unwrap_err();
    assert_eq!(err.kind, AssetGenErrorKind::Offline);
}
