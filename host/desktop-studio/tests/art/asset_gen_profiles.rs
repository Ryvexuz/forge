//! Integration tests for IW4-C persisted Studio asset-generation provider profiles.

use crate::scratch;

use desktop_studio::asset_gen::profiles as asset_gen_profiles_under_test;

use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;

use agent_api::asset_gen::{
    AssetGenJobState, AssetGenOperation, FallbackPolicy, GenerateImageRequest, OFFLINE_PROVIDER_ID,
};
use asset_gen_profiles_under_test::{
    AssetGenProfileError, AssetGenProfileStore, MAX_PROFILE_FILE_BYTES, PROFILE_SCHEMA_VERSION,
    PROFILES_SIDECAR_FILENAME, PROFILES_STUDIO_DOC_KEY, ProfileKind, ProviderProfile,
};
use desktop_studio::StudioSessionData;
use desktop_studio::asset_gen::AssetGenStudioController;

fn test_dir(prefix: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), prefix)
}

fn closed_loopback_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback port");
    let port = listener.local_addr().expect("local_addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn sample_full_store() -> AssetGenProfileStore {
    let mut comfy_templates = BTreeMap::new();
    comfy_templates.insert(
        AssetGenOperation::GenerateImage,
        r#"{"1":{"inputs":{"text":"{{prompt}}","width":{{width}},"height":{{height}}}}}"#
            .to_owned(),
    );
    comfy_templates.insert(
        AssetGenOperation::RemoveBg,
        r#"{"2":{"inputs":{"image":"{{image_base64}}"}}}"#.to_owned(),
    );

    let mut diffusers_http = ProviderProfile::diffusers_http(
        "local-diffusers-http",
        "Local Diffusers HTTP",
        "http://127.0.0.1:8123",
    );
    diffusers_http.timeout_ms = Some(5_000);

    let mut diffusers_sub = ProviderProfile::diffusers_subprocess(
        "local-diffusers-sub",
        "Local Diffusers Worker",
        "forge-diffusers-worker",
        vec!["--device".to_owned(), "cpu".to_owned()],
    );
    diffusers_sub.timeout_ms = Some(15_000);

    let mut onnx_cli = ProviderProfile::onnx_trt_cli(
        "local-onnx-cli",
        "ONNX/TRT CLI",
        "forge-onnx-runner",
        vec!["--fp16".to_owned()],
        Some(PathBuf::from("/opt/forge/models")),
    );
    onnx_cli.timeout_ms = Some(8_000);

    let mut onnx_http = ProviderProfile::onnx_trt_http(
        "local-onnx-http",
        "ONNX/TRT HTTP",
        "http://127.0.0.1:8234",
    );
    onnx_http.timeout_ms = Some(4_000);

    let mut comfy = ProviderProfile::comfyui(
        "local-comfy",
        "Local ComfyUI",
        "http://127.0.0.1:8188",
        comfy_templates,
    );
    comfy.timeout_ms = Some(12_000);

    AssetGenProfileStore {
        schema: PROFILE_SCHEMA_VERSION,
        active: Some("local-mock".to_owned()),
        fallback: FallbackPolicy::FallbackToFirstHealthy,
        providers: vec![
            ProviderProfile::offline(),
            ProviderProfile::mock("local-mock", "Studio Local Mock"),
            diffusers_http,
            diffusers_sub,
            onnx_cli,
            onnx_http,
            comfy,
        ],
    }
}

#[test]
fn json_roundtrip_all_seven_kinds_and_registry_build() {
    let store = sample_full_store();
    assert_eq!(store.providers.len(), ProfileKind::ALL.len());
    for (profile, expected_kind) in store.providers.iter().zip(ProfileKind::ALL) {
        assert_eq!(profile.kind, expected_kind);
        assert_eq!(
            ProfileKind::from_name(&expected_kind.to_string()),
            Some(expected_kind)
        );
    }

    let pretty = store.to_json_pretty().expect("pretty JSON serialize");
    let from_pretty = AssetGenProfileStore::from_json_str(&pretty).expect("parse pretty JSON");
    assert_eq!(from_pretty, store);

    let canonical = store.to_json_canonical().expect("canonical JSON serialize");
    let from_canonical =
        AssetGenProfileStore::from_json_str(&canonical).expect("parse canonical JSON");
    assert_eq!(from_canonical, store);

    // Building a registry must succeed for all 7 kinds without spawning or connecting.
    let registry = store.build_registry().expect("build standalone registry");
    assert_eq!(registry.active_provider_id(), Some("local-mock"));
    assert_eq!(
        registry.fallback_policy(),
        FallbackPolicy::FallbackToFirstHealthy
    );
    let listed = registry.list_providers();
    assert_eq!(listed.len(), 7);

    // Minimal JSON omitting optional fields and fallback defaults cleanly.
    let minimal = r#"{
        "schema": 1,
        "active": "m1",
        "providers": [
            { "id": "m1", "display_name": "Minimal Mock", "kind": "mock" }
        ]
    }"#;
    let parsed = AssetGenProfileStore::from_json_str(minimal).expect("parse minimal JSON");
    assert_eq!(parsed.fallback, FallbackPolicy::FallbackToOffline);
    assert_eq!(parsed.active.as_deref(), Some("m1"));
    assert_eq!(parsed.providers.len(), 1);
    assert!(parsed.providers[0].args.is_empty());
    assert!(parsed.providers[0].workflow_templates.is_empty());
}

#[test]
fn sidecar_atomic_save_load_and_size_cap() {
    let dir = test_dir("asset-gen-profiles-sidecar");
    let store = sample_full_store();

    let saved_path = store
        .save_to_project_dir(&dir)
        .expect("atomic save to project dir");
    assert_eq!(saved_path, AssetGenProfileStore::sidecar_path(&dir));
    assert_eq!(
        saved_path.file_name().and_then(|n| n.to_str()),
        Some(PROFILES_SIDECAR_FILENAME)
    );

    let loaded = AssetGenProfileStore::load_from_project_dir(&dir).expect("load sidecar");
    assert_eq!(loaded, store);

    // Overwrite atomically with offline default and ensure no leftover temp files remain.
    let updated = AssetGenProfileStore::offline_default();
    updated
        .save_to_project_dir(&dir)
        .expect("overwrite sidecar atomically");
    let reloaded = AssetGenProfileStore::load_from_project_dir(&dir).expect("reload updated");
    assert_eq!(reloaded, updated);

    let entries: Vec<String> = fs::read_dir(&dir)
        .expect("read project dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert_eq!(entries, vec![PROFILES_SIDECAR_FILENAME.to_owned()]);

    // Enforce 256 KiB cap on disk load.
    let oversized_path = dir.join("oversized.json");
    let oversized_bytes = vec![b' '; MAX_PROFILE_FILE_BYTES + 1];
    fs::write(&oversized_path, &oversized_bytes).expect("write oversized file");
    let err = AssetGenProfileStore::load_from_path(&oversized_path)
        .expect_err("files above 256 KiB must be rejected");
    assert!(
        matches!(
            err,
            AssetGenProfileError::FileTooLarge {
                max_bytes,
                ..
            } if max_bytes == MAX_PROFILE_FILE_BYTES
        ),
        "expected FileTooLarge, got: {err:?}"
    );
    assert!(err.to_string().contains("exceeding"));

    // Enforce 256 KiB cap on raw JSON string load.
    let oversized_str = " ".repeat(MAX_PROFILE_FILE_BYTES + 1);
    let str_err = AssetGenProfileStore::from_json_str(&oversized_str)
        .expect_err("JSON payloads above 256 KiB must be rejected");
    assert!(matches!(
        str_err,
        AssetGenProfileError::PayloadTooLarge { .. }
    ));

    // Reject directory at file path.
    let sub_dir = dir.join("not_a_file");
    fs::create_dir(&sub_dir).expect("create subdir");
    let dir_err = AssetGenProfileStore::load_from_path(&sub_dir)
        .expect_err("directory path must be rejected");
    assert!(matches!(dir_err, AssetGenProfileError::NotARegularFile { .. }));

    // Reject invalid UTF-8 file.
    let bad_utf8_path = dir.join("bad_utf8.json");
    fs::write(&bad_utf8_path, [0xFF, 0xFE, 0xFD]).expect("write invalid UTF-8");
    let utf8_err = AssetGenProfileStore::load_from_path(&bad_utf8_path)
        .expect_err("invalid UTF-8 must be rejected");
    assert!(matches!(utf8_err, AssetGenProfileError::InvalidUtf8 { .. }));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_file_preservation_and_offline_default_fallback() {
    let dir = test_dir("asset-gen-profiles-corrupt");

    // Missing sidecar in a valid project dir falls back cleanly with no error.
    let (missing_store, missing_err) = AssetGenProfileStore::load_or_offline_default(&dir);
    assert_eq!(missing_store, AssetGenProfileStore::default());
    assert_eq!(missing_store, AssetGenProfileStore::offline_default());
    assert!(missing_err.is_none());

    // Save a valid sidecar first.
    let valid = AssetGenProfileStore {
        schema: PROFILE_SCHEMA_VERSION,
        active: Some("mock-a".to_owned()),
        fallback: FallbackPolicy::Strict,
        providers: vec![
            ProviderProfile::offline(),
            ProviderProfile::mock("mock-a", "Mock A"),
        ],
    };
    let sidecar = valid.save_to_project_dir(&dir).expect("save valid sidecar");
    let original_bytes = fs::read(&sidecar).expect("read valid sidecar bytes");

    // Attempt to save invalid stores: existing valid sidecar must remain byte-for-byte intact.
    let invalid_cases = vec![
        AssetGenProfileStore {
            schema: 99,
            ..valid.clone()
        },
        AssetGenProfileStore {
            active: Some("does-not-exist".to_owned()),
            ..valid.clone()
        },
        AssetGenProfileStore {
            providers: vec![
                ProviderProfile::mock("dup", "Dup 1"),
                ProviderProfile::mock("dup", "Dup 2"),
            ],
            active: Some("dup".to_owned()),
            ..valid.clone()
        },
        AssetGenProfileStore {
            providers: vec![ProviderProfile::diffusers_http(
                "bad-url",
                "Bad URL",
                "https://not-allowed.example",
            )],
            active: Some("bad-url".to_owned()),
            ..valid.clone()
        },
    ];
    for bad_store in invalid_cases {
        assert!(
            bad_store.save_to_project_dir(&dir).is_err(),
            "invalid store must fail to save"
        );
        assert_eq!(
            fs::read(&sidecar).expect("read preserved sidecar"),
            original_bytes,
            "failed save must never clobber existing valid sidecar"
        );
    }

    // Corrupt the file on disk: strict load fails clearly; fallback helper returns offline default + err.
    fs::write(&sidecar, "{ \"schema\": 1, \"providers\": [corrupt").expect("write corrupt JSON");
    let strict_err = AssetGenProfileStore::load_from_project_dir(&dir)
        .expect_err("corrupt JSON must fail strict load");
    assert!(matches!(strict_err, AssetGenProfileError::InvalidJson { .. }));

    let (fallback_store, fallback_err) = AssetGenProfileStore::load_or_offline_default(&dir);
    assert_eq!(fallback_store, AssetGenProfileStore::offline_default());
    assert!(matches!(
        fallback_err,
        Some(AssetGenProfileError::InvalidJson { .. })
    ));

    // Unsupported schema version also fails clearly and falls back to offline default.
    fs::write(
        &sidecar,
        r#"{"schema": 2, "active": null, "fallback": "strict", "providers": []}"#,
    )
    .expect("write unsupported schema");
    let (schema_fallback, schema_err) = AssetGenProfileStore::load_or_offline_default(&dir);
    assert_eq!(schema_fallback, AssetGenProfileStore::offline_default());
    assert!(matches!(
        schema_err,
        Some(AssetGenProfileError::UnsupportedSchema {
            found: 2,
            expected: 1
        })
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn symlink_refusal_on_load_and_save() {
    use std::os::unix::fs::symlink;

    let base = test_dir("asset-gen-profiles-symlink");
    let project_dir = base.join("project");
    let outside_dir = base.join("outside");
    fs::create_dir_all(&project_dir).expect("create project dir");
    fs::create_dir_all(&outside_dir).expect("create outside dir");

    let real_outside_file = outside_dir.join("real_profiles.json");
    let store = AssetGenProfileStore::offline_default();
    let real_json = store.to_json_pretty().expect("serialize default");
    fs::write(&real_outside_file, &real_json).expect("write outside file");

    // 1. Symlinked sidecar file must be refused on both load and save without touching target.
    let symlink_sidecar = AssetGenProfileStore::sidecar_path(&project_dir);
    symlink(&real_outside_file, &symlink_sidecar).expect("create sidecar symlink");

    let load_err = AssetGenProfileStore::load_from_project_dir(&project_dir)
        .expect_err("symlinked sidecar must be refused on load");
    assert!(matches!(
        load_err,
        AssetGenProfileError::SymlinkRefused { .. }
    ));

    let (fallback_store, fallback_err) =
        AssetGenProfileStore::load_or_offline_default(&project_dir);
    assert_eq!(fallback_store, AssetGenProfileStore::offline_default());
    assert!(matches!(
        fallback_err,
        Some(AssetGenProfileError::SymlinkRefused { .. })
    ));

    let modified = AssetGenProfileStore {
        schema: PROFILE_SCHEMA_VERSION,
        active: Some("mock-x".to_owned()),
        fallback: FallbackPolicy::Strict,
        providers: vec![ProviderProfile::mock("mock-x", "Mock X")],
    };
    let save_err = modified
        .save_to_project_dir(&project_dir)
        .expect_err("symlinked sidecar must be refused on save");
    assert!(matches!(
        save_err,
        AssetGenProfileError::SymlinkRefused { .. }
    ));
    assert_eq!(
        fs::read_to_string(&real_outside_file).expect("read outside target"),
        real_json,
        "symlink target file must remain untouched"
    );

    // 2. Dangling symlink sidecar must also be refused on save without creating target.
    fs::remove_file(&symlink_sidecar).expect("remove first symlink");
    let nonexistent_target = outside_dir.join("should_not_be_created.json");
    symlink(&nonexistent_target, &symlink_sidecar).expect("create dangling symlink");
    let dangling_err = modified
        .save_to_project_dir(&project_dir)
        .expect_err("dangling symlink must be refused on save");
    assert!(matches!(
        dangling_err,
        AssetGenProfileError::SymlinkRefused { .. }
    ));
    assert!(!nonexistent_target.exists());

    // 3. Symlinked project directory must be refused on both load and save.
    let symlink_project = base.join("project_link");
    symlink(&outside_dir, &symlink_project).expect("create dir symlink");
    let dir_save_err = store
        .save_to_project_dir(&symlink_project)
        .expect_err("symlinked project dir must be refused on save");
    assert!(matches!(
        dir_save_err,
        AssetGenProfileError::SymlinkRefused { .. }
    ));
    let dir_load_err = AssetGenProfileStore::load_from_project_dir(&symlink_project)
        .expect_err("symlinked project dir must be refused on load");
    assert!(matches!(
        dir_load_err,
        AssetGenProfileError::SymlinkRefused { .. }
    ));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn rejects_secret_fields_unknown_fields_and_url_userinfo() {
    let secret_sentinel = "sk-super-secret-value-do-not-log";

    let root_secret_cases = [
        format!(
            r#"{{"schema":1,"active":null,"fallback":"strict","api_key":"{secret_sentinel}","providers":[]}}"#
        ),
        format!(
            r#"{{"schema":1,"active":null,"fallback":"strict","auth_token":"{secret_sentinel}","providers":[]}}"#
        ),
        format!(
            r#"{{"schema":1,"active":null,"fallback":"strict","secret":"{secret_sentinel}","providers":[]}}"#
        ),
    ];
    for json in &root_secret_cases {
        let err = AssetGenProfileStore::from_json_str(json)
            .expect_err("top-level secret field must be rejected");
        assert!(
            matches!(err, AssetGenProfileError::SecretFieldRejected { .. }),
            "expected SecretFieldRejected, got: {err:?}"
        );
        assert!(
            !err.to_string().contains(secret_sentinel),
            "error message must never leak secret values"
        );
    }

    let provider_secret_cases = [
        format!(
            r#"{{"schema":1,"active":"m1","providers":[{{"id":"m1","display_name":"M","kind":"mock","api_key":"{secret_sentinel}"}}]}}"#
        ),
        format!(
            r#"{{"schema":1,"active":"m1","providers":[{{"id":"m1","display_name":"M","kind":"mock","bearerToken":"{secret_sentinel}"}}]}}"#
        ),
        format!(
            r#"{{"schema":1,"active":"m1","providers":[{{"id":"m1","display_name":"M","kind":"mock","client_secret":"{secret_sentinel}"}}]}}"#
        ),
        format!(
            r#"{{"schema":1,"active":"c1","providers":[{{"id":"c1","display_name":"C","kind":"comfyui","endpoint":"http://127.0.0.1:8188","workflow_templates":{{"api_key":"{secret_sentinel}"}}}}]}}"#
        ),
    ];
    for json in &provider_secret_cases {
        let err = AssetGenProfileStore::from_json_str(json)
            .expect_err("provider secret field must be rejected");
        assert!(
            matches!(err, AssetGenProfileError::SecretFieldRejected { .. }),
            "expected SecretFieldRejected, got: {err:?}"
        );
        assert!(!err.to_string().contains(secret_sentinel));
    }

    // Unknown fields rejected at root, provider, and workflow_templates levels.
    let unknown_root =
        r#"{"schema":1,"active":null,"providers":[],"unexpected_root_key":true}"#;
    assert!(matches!(
        AssetGenProfileStore::from_json_str(unknown_root),
        Err(AssetGenProfileError::UnknownField { .. })
    ));

    let unknown_provider = r#"{"schema":1,"active":"m1","providers":[{"id":"m1","display_name":"M","kind":"mock","extra_field":123}]}"#;
    assert!(matches!(
        AssetGenProfileStore::from_json_str(unknown_provider),
        Err(AssetGenProfileError::UnknownField { .. })
    ));

    let unknown_template_op = r#"{"schema":1,"active":"c1","providers":[{"id":"c1","display_name":"C","kind":"comfyui","endpoint":"http://127.0.0.1:8188","workflow_templates":{"unknown_op":"{}"}}]}"#;
    assert!(matches!(
        AssetGenProfileStore::from_json_str(unknown_template_op),
        Err(AssetGenProfileError::UnknownField { .. })
    ));

    // Embedded credentials in HTTP URL userinfo rejected via HttpUrl::parse.
    let userinfo_url = r#"{"schema":1,"active":"d1","providers":[{"id":"d1","display_name":"D","kind":"diffusers_http","endpoint":"http://user:pass@127.0.0.1:8000"}]}"#;
    assert!(matches!(
        AssetGenProfileStore::from_json_str(userinfo_url),
        Err(AssetGenProfileError::Validation { .. })
    ));
}

#[test]
fn studio_doc_roundtrip_inside_studio_session_data() {
    let dir = test_dir("asset-gen-profiles-studio-doc");
    let store = sample_full_store();
    let (key, payload) = store.to_studio_doc();
    assert_eq!(key, PROFILES_STUDIO_DOC_KEY);

    // Embed inside a real StudioSessionData, serialize BSSESSION 6 text, and parse back.
    let mut session = StudioSessionData::from_text("BSSESSION 1\n").expect("default session");
    session
        .set_studio_doc(&key, payload)
        .expect("embed asset_gen_profiles in studio_docs");
    let serialized = session.to_text();

    let restored_session =
        StudioSessionData::from_text_in(&serialized, &dir).expect("parse BSSESSION 6");
    let (found_key, found_payload) = restored_session
        .studio_docs()
        .find(|(k, _)| *k == PROFILES_STUDIO_DOC_KEY)
        .expect("asset_gen_profiles doc must survive session round-trip");

    let decoded = AssetGenProfileStore::from_studio_doc(found_key, found_payload)
        .expect("decode embedded studio_doc");
    assert_eq!(decoded, store);

    // Reject wrong key and secret-bearing payloads.
    let wrong_key_err = AssetGenProfileStore::from_studio_doc("wrong_doc_key", found_payload)
        .expect_err("mismatched studio_doc key must fail");
    assert!(matches!(
        wrong_key_err,
        AssetGenProfileError::InvalidStudioDocKey { .. }
    ));

    let secret_payload = r#"{"schema":1,"active":null,"token":"nope","providers":[]}"#;
    let secret_err = AssetGenProfileStore::from_studio_doc(PROFILES_STUDIO_DOC_KEY, secret_payload)
        .expect_err("secret field in studio_doc must fail");
    assert!(matches!(
        secret_err,
        AssetGenProfileError::SecretFieldRejected { .. }
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn controller_apply_capture_and_atomic_error_handling() {
    let mut controller = AssetGenStudioController::new();

    // Fresh controller captures directly to offline_default.
    let initial_captured = AssetGenProfileStore::capture_from_controller(&controller);
    assert_eq!(initial_captured, AssetGenProfileStore::offline_default());

    // Apply a multi-provider mock profile store.
    let mock_store = AssetGenProfileStore {
        schema: PROFILE_SCHEMA_VERSION,
        active: Some("mock-primary".to_owned()),
        fallback: FallbackPolicy::FallbackToFirstHealthy,
        providers: vec![
            ProviderProfile::offline(),
            ProviderProfile::mock("mock-primary", "Primary Studio Mock"),
            ProviderProfile::mock("mock-backup", "Backup Studio Mock"),
        ],
    };
    mock_store
        .apply_to_controller(&mut controller)
        .expect("apply mock profile store to controller");

    assert_eq!(
        controller.registry().active_provider_id(),
        Some("mock-primary")
    );
    assert_eq!(
        controller.fallback_policy(),
        FallbackPolicy::FallbackToFirstHealthy
    );

    // Confirm applied provider actually executes generation jobs cleanly.
    let req = GenerateImageRequest {
        prompt: "studio profile smoke test".to_owned(),
        width: 256,
        height: 256,
        ..GenerateImageRequest::default()
    };
    let job_id = controller
        .submit_generate_image(&req)
        .expect("applied mock provider must execute generate_image");
    let tracked = controller
        .jobs()
        .iter()
        .find(|j| j.job_id == job_id)
        .expect("submitted job must be tracked");
    assert_eq!(tracked.provider_id, "mock-primary");
    assert_eq!(tracked.state, AssetGenJobState::Succeeded);

    // Capture from controller round-trips active, fallback, and providers (BTreeMap order).
    let captured = AssetGenProfileStore::capture_from_controller(&controller);
    assert_eq!(captured.schema, PROFILE_SCHEMA_VERSION);
    assert_eq!(captured.active.as_deref(), Some("mock-primary"));
    assert_eq!(captured.fallback, FallbackPolicy::FallbackToFirstHealthy);
    assert_eq!(captured.providers.len(), 3);
    assert_eq!(
        captured
            .providers
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        vec!["mock-backup", "mock-primary", OFFLINE_PROVIDER_ID]
    );

    // Invalid store must fail closed without mutating controller state.
    let bad_store = AssetGenProfileStore {
        schema: PROFILE_SCHEMA_VERSION,
        active: Some("nonexistent".to_owned()),
        fallback: FallbackPolicy::Strict,
        providers: vec![ProviderProfile::mock("unused", "Unused")],
    };
    let apply_err = bad_store
        .apply_to_controller(&mut controller)
        .expect_err("invalid store must fail apply_to_controller");
    assert!(matches!(apply_err, AssetGenProfileError::Validation { .. }));
    assert_eq!(
        controller.registry().active_provider_id(),
        Some("mock-primary"),
        "failed apply must not mutate active provider"
    );
    assert_eq!(
        controller.fallback_policy(),
        FallbackPolicy::FallbackToFirstHealthy,
        "failed apply must not mutate fallback policy"
    );
    assert!(
        !controller
            .registry()
            .list_providers()
            .iter()
            .any(|p| p.id == "unused"),
        "failed apply must not register partial providers"
    );

    // Apply store with active: None safely switches active provider to offline.
    let none_active = AssetGenProfileStore {
        schema: PROFILE_SCHEMA_VERSION,
        active: None,
        fallback: FallbackPolicy::Strict,
        providers: vec![ProviderProfile::offline()],
    };
    none_active
        .apply_to_controller(&mut controller)
        .expect("apply store with active: None");
    assert_eq!(
        controller.registry().active_provider_id(),
        Some(OFFLINE_PROVIDER_ID)
    );
    assert_eq!(controller.fallback_policy(), FallbackPolicy::Strict);

    // External adapter profiles preserve args, work_dir, timeout_ms, and workflow_templates
    // via capture_from_controller_preserving.
    let unreachable_url = closed_loopback_url();
    let mut comfy_templates = BTreeMap::new();
    comfy_templates.insert(
        AssetGenOperation::GenerateImage,
        r#"{"1":{"inputs":{"text":"{{prompt}}"}}}"#.to_owned(),
    );
    let mut comfy = ProviderProfile::comfyui(
        "ext-comfy",
        "External ComfyUI",
        unreachable_url.clone(),
        comfy_templates.clone(),
    );
    comfy.timeout_ms = Some(150);

    let mut onnx = ProviderProfile::onnx_trt_cli(
        "ext-onnx",
        "External ONNX CLI",
        "nonexistent-forge-onnx-binary-iw4c",
        vec!["--threads".to_owned(), "2".to_owned()],
        Some(PathBuf::from("/tmp/forge-onnx-wd")),
    );
    onnx.timeout_ms = Some(200);

    let ext_store = AssetGenProfileStore {
        schema: PROFILE_SCHEMA_VERSION,
        active: Some("ext-comfy".to_owned()),
        fallback: FallbackPolicy::FallbackToOffline,
        providers: vec![ProviderProfile::offline(), comfy, onnx],
    };

    let mut ext_controller = AssetGenStudioController::new();
    ext_store
        .apply_to_controller(&mut ext_controller)
        .expect("apply external adapter profiles");

    let preserved =
        AssetGenProfileStore::capture_from_controller_preserving(&ext_controller, Some(&ext_store));
    assert_eq!(preserved.active.as_deref(), Some("ext-comfy"));
    let captured_comfy = preserved
        .providers
        .iter()
        .find(|p| p.id == "ext-comfy")
        .expect("captured comfyui profile");
    assert_eq!(captured_comfy.kind, ProfileKind::ComfyUi);
    assert_eq!(captured_comfy.endpoint.as_deref(), Some(unreachable_url.as_str()));
    assert_eq!(captured_comfy.timeout_ms, Some(150));
    assert_eq!(captured_comfy.workflow_templates, comfy_templates);

    let captured_onnx = preserved
        .providers
        .iter()
        .find(|p| p.id == "ext-onnx")
        .expect("captured onnx_trt_cli profile");
    assert_eq!(captured_onnx.kind, ProfileKind::OnnxTrtCli);
    assert_eq!(
        captured_onnx.program.as_deref(),
        Some("nonexistent-forge-onnx-binary-iw4c")
    );
    assert_eq!(
        captured_onnx.args,
        vec!["--threads".to_owned(), "2".to_owned()]
    );
    assert_eq!(
        captured_onnx.work_dir,
        Some(PathBuf::from("/tmp/forge-onnx-wd"))
    );
    assert_eq!(captured_onnx.timeout_ms, Some(200));
}
