use std::collections::BTreeMap;

use agent_api::{
    AgentError, AgentOperation, AgentRequest, AgentResponse, AgentSession, BackendExecutionReport,
    BackendMaturity, CAPABILITY_SCHEMA_VERSION, CapabilityDomain, CapabilityPolicy,
    CapabilityRegistry, ControlledComparisonSpec, FidelityMode, LightKind, PolicyBudget,
    ResponsePayload, ResponseStatus, parse_json, to_json_canonical,
};

#[test]
fn capability_registry_v1_covers_all_domains_and_roundtrips_json() {
    let reg = CapabilityRegistry::v1_default();
    assert_eq!(reg.schema_version, CAPABILITY_SCHEMA_VERSION);
    assert_eq!(reg.schema_version, "v1");

    for domain in CapabilityDomain::all() {
        assert!(
            !reg.by_domain(domain).is_empty(),
            "missing capability descriptor for domain {domain:?}"
        );
    }
    assert_eq!(reg.domains().len(), CapabilityDomain::all().len());

    // Verify all Stage 6 backends are discoverable and never overclaim ProductionQualified.
    let expected_backends = [
        ("numerics.compute", "faer"),
        ("numerics.compute", "rustfft"),
        ("numerics.compute", "nedo_fairing"),
        ("asset_db.query", "rkyv_lz4"),
        ("geometry.mesh_ops", "spatial_tree"),
        ("geometry.mesh_ops", "robust"),
        ("geometry.mesh_ops", "meshopt"),
        ("rendering.invoke_headless", "embree4"),
        ("rendering.invoke_headless", "studio_bvh"),
        ("code_intel.analyze", "tree_sitter_cst"),
        ("code_intel.analyze", "tree_sitter_index"),
        ("nodegraph.execute_wasm", "wasmi_sandbox"),
        ("physics.rigid_body", "rigid_bodies"),
        ("physics.rigid_body", "builtin_pgs"),
        ("physics.soft_body", "nedo_soft_body"),
        ("physics.soft_body", "pure_xpbd"),
        ("simulation.fem", "fem_direct_factor"),
        ("simulation.fem", "fem_nonlinear_nedo"),
    ];
    for (cap_id, backend_id) in expected_backends {
        let b = reg
            .find_backend(cap_id, backend_id)
            .unwrap_or_else(|| panic!("missing backend {cap_id}/{backend_id}"));
        assert_ne!(
            b.maturity,
            BackendMaturity::ProductionQualified,
            "{cap_id}/{backend_id} must not overclaim ProductionQualified"
        );
    }
    for (cap_id, b) in reg.all_backends() {
        assert_ne!(
            b.maturity,
            BackendMaturity::ProductionQualified,
            "registry backend {cap_id}/{} must not overclaim ProductionQualified",
            b.id
        );
    }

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
fn headless_l0_protocol_configures_scene_queries_db_and_rejects_unwired_compute() {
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

    // 2. Configure scene entity, material, and lighting headlessly (pure L0 state/AssetDb).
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
    // Pure scene config must NOT fabricate fake 24-vert steel CAD parts in LiveDocument.
    assert!(sess.doc.get_part("hero_chassis").is_none());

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

    // 3. Layer-0 must fail closed (zero silent shadow mocks) for compute-backed ops:
    //    real execution is provided by Layer-3 `desktop-studio::CapabilityPipeline`.
    let render_req = AgentRequest::new(
        "req-5",
        AgentOperation::InvokeRender {
            output_uri: "renders/ref_256.raw".into(),
            width: 32,
            height: 32,
            samples_per_pixel: 16,
            aovs: vec!["albedo".into(), "normal".into()],
            seed: 42,
        },
    );
    assert!(sess.preflight_request(&render_req).is_ok());
    let render_resp = AgentResponse::from_json(&sess.execute_json(&render_req.to_json().unwrap())).unwrap();
    assert_eq!(render_resp.status, ResponseStatus::Error);
    assert_eq!(render_resp.error.unwrap().code, "unsupported_capability");

    let enh_req = AgentRequest::new(
        "req-6",
        AgentOperation::InvokeEnhancement {
            input_uri: "renders/ref_256.raw".into(),
            output_uri: "renders/upscaled.raw".into(),
            scale_factor: 2,
            fidelity_mode: FidelityMode::FaithfulReconstruction,
            algorithm: "lanczos3".into(),
            denoise: true,
        },
    );
    assert!(sess.preflight_request(&enh_req).is_ok());
    let enh_resp = AgentResponse::from_json(&sess.execute_json(&enh_req.to_json().unwrap())).unwrap();
    assert_eq!(enh_resp.status, ResponseStatus::Error);
    assert_eq!(enh_resp.error.unwrap().code, "unsupported_capability");

    let mut thresholds = BTreeMap::new();
    thresholds.insert("psnr_db".into(), 20.0);
    thresholds.insert("ssim".into(), 0.70);
    thresholds.insert("ciede2000".into(), 10.0);
    let spec = ControlledComparisonSpec {
        comparison_id: "cmp-001".into(),
        reference_uri: "renders/ref_256.raw".into(),
        candidate_uris: vec!["renders/ref_256.raw".into()],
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
    let spec_roundtrip = ControlledComparisonSpec::from_json(&spec.to_json().unwrap()).unwrap();
    assert_eq!(spec_roundtrip, spec);
    let extra = spec.to_json().unwrap().replace(
        "\"locked_seed\":",
        "\"lock_seed\":99,\"locked_seed\":",
    );
    assert!(ControlledComparisonSpec::from_json(&extra).unwrap_err().to_string().contains("lock_seed"));

    let cmp_req = AgentRequest::new("req-7", AgentOperation::RunControlledComparison { spec });
    assert!(sess.preflight_request(&cmp_req).is_ok());
    let cmp_resp = AgentResponse::from_json(&sess.execute_json(&cmp_req.to_json().unwrap())).unwrap();
    assert_eq!(cmp_resp.status, ResponseStatus::Error);
    assert_eq!(cmp_resp.error.unwrap().code, "unsupported_capability");

    // 4. Query AssetDb via JSON request, including transitive dependents of material asset.
    let query_req = AgentRequest::new(
        "req-8",
        AgentOperation::QueryAssetDb {
            uri_prefix: Some("scene://".into()),
            kind: Some("scene".into()),
            include_dependents_of: Some("materials://hero_chassis/AnodizedGold".into()),
        },
    );
    let query_resp = AgentResponse::from_json(&sess.execute_json(&query_req.to_json().unwrap())).unwrap();
    assert_eq!(query_resp.status, ResponseStatus::Ok);
    match query_resp.payload.unwrap() {
        ResponsePayload::AssetQueryCompleted(q) => {
            assert_eq!(q.total_matched, 1);
            assert_eq!(q.assets[0].uri, "scene://entities/hero_chassis");
        }
        other => panic!("unexpected query payload: {other:?}"),
    }
}

#[test]
fn permission_boundaries_and_budgets_reject_silent_hallucination_and_over_budget_requests() {
    let mut sess = AgentSession::new(PolicyBudget::default());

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

    // Explicitly opting in passes the policy gate; L0 still refuses to synthesize pixels without L3 backend.
    sess.set_capability_policy(CapabilityPolicy {
        allow_generative_enhancement: true,
        denied_capabilities: vec![],
    });
    let enh_allowed_req = AgentRequest::new(
        "gen-ok",
        AgentOperation::InvokeEnhancement {
            input_uri: "renders/in.raw".into(),
            output_uri: "renders/out_gen.raw".into(),
            scale_factor: 2,
            fidelity_mode: FidelityMode::GenerativeEnhancement,
            algorithm: "neural_gated".into(),
            denoise: false,
        },
    );
    assert!(sess.preflight_request(&enh_allowed_req).is_ok());
    let allowed_gen = sess.execute_request(enh_allowed_req);
    assert_eq!(allowed_gen.status, ResponseStatus::Error);
    assert_eq!(allowed_gen.error.unwrap().code, "unsupported_capability");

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

#[test]
fn invoke_backend_preflights_validates_backends_and_rejects_layer0_mock() {
    let mut sess = AgentSession::new(PolicyBudget::default());

    let req = AgentRequest::new(
        "be-1",
        AgentOperation::InvokeBackend {
            capability_id: "physics.rigid_body".into(),
            backend_id: Some("rigid_bodies".into()),
            action: "step_drop".into(),
            params: BTreeMap::new(),
        },
    );
    assert!(sess.preflight_request(&req).is_ok());

    let wire = req.to_json().unwrap();
    let decoded_req = AgentRequest::from_json(&wire).unwrap();
    assert_eq!(decoded_req, req);

    // Layer-0 refuses to execute compute-backed InvokeBackend without Layer-3 CapabilityPipeline.
    let resp = AgentResponse::from_json(&sess.execute_json(&wire)).unwrap();
    assert_eq!(resp.status, ResponseStatus::Error);
    assert_eq!(resp.error.unwrap().code, "unsupported_capability");

    // Unknown backend fails preflight cleanly.
    let bad_be = AgentRequest::new(
        "be-bad",
        AgentOperation::InvokeBackend {
            capability_id: "physics.rigid_body".into(),
            backend_id: Some("nonexistent_solver".into()),
            action: "step_drop".into(),
            params: BTreeMap::new(),
        },
    );
    assert!(matches!(
        sess.preflight_request(&bad_be),
        Err(AgentError::UnsupportedCapability(_))
    ));

    // BackendExecutionReport JSON roundtrip.
    let mut metrics = BTreeMap::new();
    metrics.insert("final_y_m".into(), 0.75);
    let mut details = BTreeMap::new();
    details.insert("solver".into(), "Bodies".into());
    let rep = BackendExecutionReport {
        capability_id: "physics.rigid_body".into(),
        backend_id: "rigid_bodies".into(),
        provider: "Broadsword bodies".into(),
        maturity: BackendMaturity::Integrated,
        action: "step_drop".into(),
        metrics,
        details,
        output_uri: None,
        is_software_fallback: false,
        backend_label: "Broadsword bodies".into(),
    };
    let ok_resp = AgentResponse::ok("be-ok", ResponsePayload::BackendCompleted(rep));
    let roundtrip = AgentResponse::from_json(&ok_resp.to_json().unwrap()).unwrap();
    assert_eq!(roundtrip, ok_resp);
}

struct StubProvider {
    cap_id: &'static str,
    bid: &'static str,
    contract: agent_api::CapabilityContract,
}

impl StubProvider {
    fn new(
        cap_id: &'static str,
        bid: &'static str,
        maturity: BackendMaturity,
    ) -> Self {
        use agent_api::{
            BackendDescriptor, CapabilityBudget, CapabilityContract, ContractParameter,
            MAX_WASM_FUEL_CEILING, OutputFieldSpec, OutputShapeSpec, PermissionBoundary,
            PermissionScope, canonical_error_codes,
        };
        let contract = CapabilityContract {
            capability_id: cap_id.to_string(),
            backend_id: bid.to_string(),
            domain: CapabilityDomain::Numerics,
            backend: BackendDescriptor {
                id: bid.to_string(),
                provider: format!("stub-{bid}"),
                license: "MIT".to_string(),
                crate_path: "core/agent-api".to_string(),
                maturity,
                summary: "test stub provider".to_string(),
                is_default: false,
            },
            actions: vec!["run".to_string()],
            parameters: vec![
                ContractParameter::uint_strict("fuel", "strict fuel", 100, 1, MAX_WASM_FUEL_CEILING),
                ContractParameter::float_finite("alpha", "finite float", 1.0),
            ],
            output_shape: OutputShapeSpec::backend_report(
                vec![OutputFieldSpec::new("alpha", "f64", "echoed alpha")],
                vec![],
                false,
            ),
            error_codes: canonical_error_codes()
                .into_iter()
                .map(str::to_string)
                .collect(),
            resource_budget: CapabilityBudget {
                max_resolution: [0, 0],
                max_samples_per_pixel: 0,
                max_memory_mb: 64,
                max_timeout_ms: 1000,
                max_batch_items: 8,
            },
            permission: PermissionBoundary {
                scope: PermissionScope::Compute,
                requires_explicit_approval: false,
                allow_generative_hallucination: false,
                allowed_modes: vec!["headless".into()],
                denied_operations: vec![],
            },
            security_policies: vec!["reject_unknown_keys".into()],
        };
        Self {
            cap_id,
            bid,
            contract,
        }
    }
}

impl agent_api::CapabilityProvider for StubProvider {
    fn capability_id(&self) -> &'static str {
        self.cap_id
    }

    fn backend_id(&self) -> &'static str {
        self.bid
    }

    fn contract(&self) -> &agent_api::CapabilityContract {
        &self.contract
    }

    fn execute(
        &self,
        params: &agent_api::ValidatedParams,
    ) -> Result<agent_api::CapabilityOutcome, AgentError> {
        let mut out = agent_api::CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("alpha".into(), params.req_f64("alpha")?);
        Ok(out)
    }
}

#[test]
fn provider_registry_deterministic_selection_and_contract_validation() {
    use agent_api::{JsonValue, ProviderRegistry};

    let mut reg = ProviderRegistry::new();
    // Register out of lexicographical and maturity order to prove BTreeMap determinism.
    reg.register(Box::new(StubProvider::new(
        "test.cap",
        "zeta_integrated",
        BackendMaturity::Integrated,
    )))
    .unwrap();
    reg.register(Box::new(StubProvider::new(
        "test.cap",
        "aaa_evaluated",
        BackendMaturity::Evaluated,
    )))
    .unwrap();
    reg.register(Box::new(StubProvider::new(
        "test.cap",
        "beta_integrated",
        BackendMaturity::Integrated,
    )))
    .unwrap();

    // Duplicate registration must fail closed.
    let dup = reg.register(Box::new(StubProvider::new(
        "test.cap",
        "beta_integrated",
        BackendMaturity::Integrated,
    )));
    assert!(matches!(dup, Err(AgentError::ValidationFailed(_))));

    // None selects highest maturity (Integrated > Evaluated), tie-broken lexicographically ("beta_integrated" < "zeta_integrated").
    assert_eq!(reg.select("test.cap", None).unwrap().backend_id(), "beta_integrated");

    // Adding ProductionQualified overrides Integrated regardless of lexicographical order.
    reg.register(Box::new(StubProvider::new(
        "test.cap",
        "omega_prod",
        BackendMaturity::ProductionQualified,
    )))
    .unwrap();
    assert_eq!(reg.select("test.cap", None).unwrap().backend_id(), "omega_prod");

    // Exact requested_backend match overrides default order; unknown backend fails closed.
    assert_eq!(
        reg.select("test.cap", Some("aaa_evaluated")).unwrap().backend_id(),
        "aaa_evaluated"
    );
    assert!(matches!(
        reg.select("test.cap", Some("missing_backend")),
        Err(AgentError::UnsupportedCapability(_))
    ));
    assert!(matches!(
        reg.select("missing.cap", None),
        Err(AgentError::UnsupportedCapability(_))
    ));

    // Contract validation: unknown key, wrong type, non-finite float, strict integer bounds.
    let selected = reg.select("test.cap", Some("beta_integrated")).unwrap();
    let mut bad_key = BTreeMap::new();
    bad_key.insert("unknown_param".into(), JsonValue::Int(1));
    let err = selected.contract().validate(&bad_key).unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(ref m) if m.contains("unknown_param")));

    let mut bad_type = BTreeMap::new();
    bad_type.insert("fuel".into(), JsonValue::String("ten".into()));
    let err = selected.contract().validate(&bad_type).unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(ref m) if m.contains("fuel")));

    let mut nan_float = BTreeMap::new();
    nan_float.insert("alpha".into(), JsonValue::Float(f64::NAN));
    let err = selected.contract().validate(&nan_float).unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(ref m) if m.contains("alpha")));

    let mut bad_fuel = BTreeMap::new();
    bad_fuel.insert("fuel".into(), JsonValue::Int(0));
    let err = selected.contract().validate(&bad_fuel).unwrap_err();
    assert!(matches!(err, AgentError::ValidationFailed(ref m) if m.contains("fuel")));

    // Non-finite pass_thresholds in ControlledComparisonSpec must be rejected at preflight.
    let sess = AgentSession::new(PolicyBudget::default());
    let mut thresholds = BTreeMap::new();
    thresholds.insert("psnr_db".into(), f64::INFINITY);
    let cmp_req = AgentRequest::new(
        "cmp-nan",
        AgentOperation::RunControlledComparison {
            spec: ControlledComparisonSpec {
                comparison_id: "c1".into(),
                reference_uri: "r".into(),
                candidate_uris: vec!["c".into()],
                metrics: vec!["psnr_db".into()],
                locked_seed: 1,
                locked_camera_id: None,
                roi_crop: None,
                fidelity_mode: FidelityMode::FaithfulReconstruction,
                pass_thresholds: thresholds,
            },
        },
    );
    assert!(matches!(
        sess.preflight_request(&cmp_req),
        Err(AgentError::ValidationFailed(_))
    ));
}

fn scene_request() -> AgentRequest {
    AgentRequest::new(
        "api01-scene",
        AgentOperation::ConfigureScene {
            entity_id: "box".into(),
            role: "geometry".into(),
            position: [0.0; 3],
            scale: [1.0; 3],
            rotation_deg: [0.0; 3],
            visible: true,
        },
    )
}

fn assert_rejected_scene(json: &str, field: &str) {
    let mut session = AgentSession::new(PolicyBudget::default());
    let response = AgentResponse::from_json(&session.execute_json(json)).unwrap();
    assert_eq!(session.entity_count(), 0, "{field} modified the scene");
    assert_eq!(session.doc.db.asset_count(), 0, "{field} created an asset");
    assert_eq!(response.status, ResponseStatus::Error);
    let err = response.error.unwrap();
    assert!(err.message.contains(field), "{err:?}");
}

#[test]
fn api01_misspelled_dry_run_cannot_commit() {
    let mut request = scene_request();
    request.dry_run = true;
    let json = request.to_json().unwrap();
    assert_rejected_scene(&json.replace("dry_run", "dry_rnu"), "dry_rnu");
    let mut session = AgentSession::new(PolicyBudget::default());
    let response = AgentResponse::from_json(&session.execute_json(&json)).unwrap();
    assert_eq!(response.status, ResponseStatus::Ok);
    assert_eq!(session.doc.db.asset_count(), 0);
    let commit =
        AgentResponse::from_json(&session.execute_json(&scene_request().to_json().unwrap()))
            .unwrap();
    let Some(ResponsePayload::SceneConfigured {
        asset_id,
        version,
        entity_id,
    }) = commit.payload
    else {
        panic!("missing scene result")
    };
    let record = session.doc.db.get_by_uri("scene://entities/box").unwrap();
    assert_eq!(entity_id, "box");
    assert_eq!((asset_id, version), (record.id.0, record.version));
}

#[test]
fn api01_unknown_operation_fields_are_not_ignored() {
    let json = scene_request().to_json().unwrap();
    assert_rejected_scene(
        &json.replace(r#""visible":"#, r#""visble":false,"visible":"#),
        "visble",
    );
}

#[test]
fn api01_duplicate_json_keys_are_rejected_before_writes() {
    let json = scene_request().to_json().unwrap();
    assert_rejected_scene(
        &json.replace(r#""dry_run":"#, r#""dry_run":true,"dry_run":"#),
        "dry_run",
    );
    assert_rejected_scene(
        &json.replace(r#""visible":"#, r#""vis\u0069ble":false,"visible":"#),
        "visible",
    );
    let backend = r#"{"schema_version":"v1","request_id":"b","operation":{"kind":"invoke_backend","capability_id":"asset_db.query","action":"snapshot_roundtrip","params":{"nodes":4,"nodes":8}}}"#;
    let err = AgentRequest::from_json(backend).unwrap_err();
    assert!(err.to_string().contains("nodes"), "{err}");
}

#[test]
fn api01_blank_request_id_cannot_mutate_the_scene() {
    let mut req = scene_request();
    req.request_id = " \t".into();
    assert_rejected_scene(&req.to_json().unwrap(), "request_id");
    let mut session = AgentSession::new(PolicyBudget::default());
    let response = session.execute_request(req);
    assert_eq!(session.entity_count(), 0);
    assert_eq!(session.doc.db.asset_count(), 0);
    assert_eq!(response.status, ResponseStatus::Error);
    assert!(response.error.unwrap().message.contains("request_id"));
}
