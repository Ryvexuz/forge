use std::collections::BTreeMap;

use agent_api::{
    AgentError, AgentOperation, AgentRequest, AgentResponse, AgentSession,
    CAPABILITY_SCHEMA_VERSION, CapabilityDomain, CapabilityPolicy, CapabilityRegistry,
    ControlledComparisonSpec, FidelityMode, LightKind, PolicyBudget, ResponsePayload,
    ResponseStatus, parse_json, to_json_canonical,
};

#[test]
fn capability_registry_v1_covers_all_eight_domains_and_roundtrips_json() {
    let reg = CapabilityRegistry::v1_default();
    assert_eq!(reg.schema_version, CAPABILITY_SCHEMA_VERSION);
    assert_eq!(reg.schema_version, "v1");

    for domain in CapabilityDomain::all() {
        assert!(
            !reg.by_domain(domain).is_empty(),
            "missing capability descriptor for domain {domain:?}"
        );
    }
    assert_eq!(reg.domains().len(), 8);

    // Enhancement capability explicitly documents no silent generative hallucination by default.
    let enh = reg.get("enhancement.upscale_or_enhance").unwrap();
    assert!(!enh.permission.allow_generative_hallucination);
    assert!(
        enh.permission
            .denied_operations
            .iter()
            .any(|op| op == "silent_generative_hallucination")
    );

    let json_a = reg.to_json().expect("serialize registry");
    let json_b = reg.to_json().expect("deterministic serialize");
    assert_eq!(json_a, json_b);

    let decoded = CapabilityRegistry::from_json(&json_a).expect("deserialize registry");
    assert_eq!(decoded, reg);

    // Unsupported future schema version must fail closed.
    let bad = json_a.replace("\"schema_version\":\"v1\"", "\"schema_version\":\"v2\"");
    let err = CapabilityRegistry::from_json(&bad).unwrap_err();
    assert!(matches!(err, AgentError::UnsupportedSchemaVersion(v) if v == "v2"));
}

#[test]
fn headless_json_workflow_configures_renders_enhances_compares_and_queries_asset_db() {
    let mut sess = AgentSession::new(PolicyBudget::default());

    // 1. Inspect capabilities over JSON wire format.
    let inspect_req = AgentRequest::new(
        "req-1",
        AgentOperation::InspectCapabilities {
            domain: Some(CapabilityDomain::Rendering),
        },
    );
    let inspect_json = sess.execute_json(&inspect_req.to_json().unwrap());
    let inspect_resp = AgentResponse::from_json(&inspect_json).unwrap();
    assert_eq!(inspect_resp.status, ResponseStatus::Ok);
    match inspect_resp.payload.unwrap() {
        ResponsePayload::Capabilities(filtered) => {
            assert_eq!(filtered.capabilities.len(), 1);
            assert!(filtered.capabilities.contains_key("rendering.invoke_headless"));
        }
        other => panic!("unexpected payload: {other:?}"),
    }

    // 2. Configure scene entity, material, and lighting headlessly.
    let scene_req = AgentRequest::new(
        "req-2",
        AgentOperation::ConfigureScene {
            entity_id: "hero_chassis".into(),
            role: "hero_prop".into(),
            position: [0.0, 1.0, 0.0],
            scale: [2.0, 1.0, 1.5],
            rotation_deg: [0.0, 45.0, 0.0],
            visible: true,
        },
    );
    let scene_resp = AgentResponse::from_json(&sess.execute_json(&scene_req.to_json().unwrap())).unwrap();
    assert_eq!(scene_resp.status, ResponseStatus::Ok);

    let mat_req = AgentRequest::new(
        "req-3",
        AgentOperation::ConfigureMaterial {
            entity_id: "hero_chassis".into(),
            material_name: "AnodizedGold".into(),
            base_color: [0.95, 0.78, 0.32, 1.0],
            roughness: 0.22,
            metallic: 0.90,
            albedo_texture_uri: None,
        },
    );
    let mat_resp = AgentResponse::from_json(&sess.execute_json(&mat_req.to_json().unwrap())).unwrap();
    assert_eq!(mat_resp.status, ResponseStatus::Ok);

    let light_req = AgentRequest::new(
        "req-4",
        AgentOperation::ConfigureLighting {
            light_id: "sun_key".into(),
            light_type: LightKind::Directional,
            direction_or_pos: [-0.4, -0.8, -0.3],
            color_rgb: [1.0, 0.96, 0.90],
            intensity: 1.4,
            environment_hdri_uri: None,
        },
    );
    let light_resp = AgentResponse::from_json(&sess.execute_json(&light_req.to_json().unwrap())).unwrap();
    assert_eq!(light_resp.status, ResponseStatus::Ok);

    // 3. Render 256-spp reference and 4-spp candidate deterministically with locked seed.
    let ref_req = AgentRequest::new(
        "req-5",
        AgentOperation::InvokeRender {
            output_uri: "renders/ref_256.raw".into(),
            width: 32,
            height: 32,
            samples_per_pixel: 256,
            aovs: vec!["albedo".into(), "normal".into()],
            seed: 42,
        },
    );
    let ref_resp = AgentResponse::from_json(&sess.execute_json(&ref_req.to_json().unwrap())).unwrap();
    assert_eq!(ref_resp.status, ResponseStatus::Ok);
    let ref_metrics = match ref_resp.payload.unwrap() {
        ResponsePayload::RenderCompleted(m) => m,
        other => panic!("unexpected render payload: {other:?}"),
    };
    assert_eq!(ref_metrics.byte_len, 8 + 32 * 32 * 4);
    assert_eq!(ref_metrics.aovs_generated, vec!["albedo", "normal"]);

    let cand_req = AgentRequest::new(
        "req-6",
        AgentOperation::InvokeRender {
            output_uri: "renders/cand_4.raw".into(),
            width: 32,
            height: 32,
            samples_per_pixel: 4,
            aovs: vec![],
            seed: 42,
        },
    );
    let cand_resp = AgentResponse::from_json(&sess.execute_json(&cand_req.to_json().unwrap())).unwrap();
    assert_eq!(cand_resp.status, ResponseStatus::Ok);

    // 4. Faithful 2x upscale + denoise of the rendered frame.
    let enh_req = AgentRequest::new(
        "req-7",
        AgentOperation::InvokeEnhancement {
            input_uri: "renders/cand_4.raw".into(),
            output_uri: "renders/cand_4_upscaled_64.raw".into(),
            scale_factor: 2,
            fidelity_mode: FidelityMode::FaithfulReconstruction,
            algorithm: "lanczos3".into(),
            denoise: true,
        },
    );
    let enh_resp = AgentResponse::from_json(&sess.execute_json(&enh_req.to_json().unwrap())).unwrap();
    assert_eq!(enh_resp.status, ResponseStatus::Ok);
    match enh_resp.payload.unwrap() {
        ResponsePayload::EnhancementCompleted(m) => {
            assert_eq!(m.output_width, 64);
            assert_eq!(m.output_height, 64);
            assert!(m.denoised);
        }
        other => panic!("unexpected enhancement payload: {other:?}"),
    }

    // 5. ControlledComparisonSpec comparing reference vs self and vs 4-spp candidate.
    let mut thresholds = BTreeMap::new();
    thresholds.insert("psnr_db".into(), 20.0);
    thresholds.insert("ssim".into(), 0.70);
    thresholds.insert("ciede2000".into(), 10.0);

    let spec = ControlledComparisonSpec {
        comparison_id: "cmp-001".into(),
        reference_uri: "renders/ref_256.raw".into(),
        candidate_uris: vec![
            "renders/ref_256.raw".into(),
            "renders/cand_4.raw".into(),
        ],
        metrics: vec![
            "rmse".into(),
            "psnr_db".into(),
            "ssim".into(),
            "edge_similarity".into(),
            "ciede2000".into(),
            "silhouette_iou".into(),
        ],
        locked_seed: 42,
        locked_camera_id: Some("cam_main".into()),
        roi_crop: Some([4, 4, 24, 24]),
        fidelity_mode: FidelityMode::FaithfulReconstruction,
        pass_thresholds: thresholds,
    };

    // Spec JSON roundtrip.
    let spec_roundtrip = ControlledComparisonSpec::from_json(&spec.to_json().unwrap()).unwrap();
    assert_eq!(spec_roundtrip, spec);

    let cmp_req = AgentRequest::new(
        "req-8",
        AgentOperation::RunControlledComparison { spec },
    );
    let cmp_resp = AgentResponse::from_json(&sess.execute_json(&cmp_req.to_json().unwrap())).unwrap();
    assert_eq!(cmp_resp.status, ResponseStatus::Ok);
    match cmp_resp.payload.unwrap() {
        ResponsePayload::ComparisonCompleted(report) => {
            assert!(report.all_passed, "expected both self and 4spp to pass thresholds: {report:?}");
            let self_cmp = &report.candidates[0];
            assert!((self_cmp.metrics["ssim"] - 1.0).abs() < 1e-9);
            assert!((self_cmp.metrics["ciede2000"] - 0.0).abs() < 1e-9);
            assert!(self_cmp.metrics["psnr_db"] >= 90.0);
            let noisy_cmp = &report.candidates[1];
            assert!(noisy_cmp.metrics["rmse"] > 0.0);
            assert!(noisy_cmp.metrics["psnr_db"] < 90.0);
        }
        other => panic!("unexpected comparison payload: {other:?}"),
    }

    // 6. Query AssetDb via JSON request, including transitive dependents of renders/cand_4.raw.
    let query_req = AgentRequest::new(
        "req-9",
        AgentOperation::QueryAssetDb {
            uri_prefix: Some("renders/".into()),
            kind: Some("texture".into()),
            include_dependents_of: Some("renders/cand_4.raw".into()),
        },
    );
    let query_resp = AgentResponse::from_json(&sess.execute_json(&query_req.to_json().unwrap())).unwrap();
    assert_eq!(query_resp.status, ResponseStatus::Ok);
    match query_resp.payload.unwrap() {
        ResponsePayload::AssetQueryCompleted(q) => {
            assert_eq!(q.total_matched, 1);
            assert_eq!(q.assets[0].uri, "renders/cand_4_upscaled_64.raw");
        }
        other => panic!("unexpected query payload: {other:?}"),
    }
}

#[test]
fn permission_boundaries_and_budgets_reject_silent_hallucination_and_over_budget_requests() {
    let mut sess = AgentSession::new(PolicyBudget::default());

    // Seed input render frame.
    let render = sess.execute_request(AgentRequest::new(
        "seed",
        AgentOperation::InvokeRender {
            output_uri: "renders/in.raw".into(),
            width: 8,
            height: 8,
            samples_per_pixel: 16,
            aovs: vec![],
            seed: 1,
        },
    ));
    assert_eq!(render.status, ResponseStatus::Ok);

    // Generative enhancement is denied unless explicitly enabled in CapabilityPolicy.
    let denied_gen = sess.execute_request(AgentRequest::new(
        "gen-denied",
        AgentOperation::InvokeEnhancement {
            input_uri: "renders/in.raw".into(),
            output_uri: "renders/out_gen.raw".into(),
            scale_factor: 2,
            fidelity_mode: FidelityMode::GenerativeEnhancement,
            algorithm: "neural_gated".into(),
            denoise: false,
        },
    ));
    assert_eq!(denied_gen.status, ResponseStatus::Error);
    assert_eq!(denied_gen.error.unwrap().code, "policy_denied");

    // Explicitly opting in allows GenerativeEnhancement.
    sess.set_capability_policy(CapabilityPolicy {
        allow_generative_enhancement: true,
        denied_capabilities: vec![],
    });
    let allowed_gen = sess.execute_request(AgentRequest::new(
        "gen-ok",
        AgentOperation::InvokeEnhancement {
            input_uri: "renders/in.raw".into(),
            output_uri: "renders/out_gen.raw".into(),
            scale_factor: 2,
            fidelity_mode: FidelityMode::GenerativeEnhancement,
            algorithm: "neural_gated".into(),
            denoise: false,
        },
    ));
    assert_eq!(allowed_gen.status, ResponseStatus::Ok);

    // Over-budget render resolution fails closed.
    let over_res = sess.execute_request(AgentRequest::new(
        "over-res",
        AgentOperation::InvokeRender {
            output_uri: "renders/too_big.raw".into(),
            width: 16384,
            height: 16384,
            samples_per_pixel: 16,
            aovs: vec![],
            seed: 1,
        },
    ));
    assert_eq!(over_res.status, ResponseStatus::Error);
    assert_eq!(over_res.error.unwrap().code, "budget_exceeded");

    // Unsupported schema version returns structured AgentErrorPayload.
    let mut bad_ver = AgentRequest::new(
        "bad-ver",
        AgentOperation::InspectCapabilities { domain: None },
    );
    bad_ver.schema_version = "v99".into();
    let bad_resp = sess.execute_request(bad_ver);
    assert_eq!(bad_resp.status, ResponseStatus::Error);
    assert_eq!(bad_resp.error.unwrap().code, "unsupported_schema_version");
}

#[test]
fn deterministic_json_codec_handles_escapes_and_rejects_malformed_input() {
    let raw = r#"{"b":-0.0,"a":"hello\n\"world\"\u00e9","c":[1,true,null]}"#;
    let parsed = parse_json(raw).unwrap();
    let canonical = to_json_canonical(&parsed).unwrap();
    // Sorted keys (a, b, c) and normalized -0.0 -> 0.0.
    assert_eq!(
        canonical,
        r#"{"a":"hello\n\"world\"é","b":0.0,"c":[1,true,null]}"#
    );

    assert!(parse_json("{bad}").is_err());
    assert!(parse_json("{\"a\":1} trailing").is_err());
    assert!(parse_json("\"unterminated").is_err());
}
