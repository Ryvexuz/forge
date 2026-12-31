use std::collections::BTreeMap;

use agent_api::{
    AgentOperation, AgentRequest, AgentResponse, AgentSession, BackendMaturity, CapabilityPolicy,
    JsonValue, PolicyBudget, ResponsePayload, ResponseStatus,
};
use desktop_studio::CapabilityPipeline;
use desktop_studio::capability_pipeline::{
    MAX_WASM_FUEL_CEILING, MAX_WASM_MEMORY_BYTES, MAX_WASM_PAYLOAD_BYTES,
    execute_real_fem_nonlinear, execute_real_rigid_body_sim_with_backend,
    execute_real_soft_body_nedo,
};
use fem::HyperelasticModel;
use live_link::{GameRigidBodyDesc, LengthUnit, MaterialSpec, UpAxis};
use rigid_body::rapier_backend::RigidBackend;
use soft_body::NedoExecMode;

fn dispatch_json(
    pipe: &CapabilityPipeline,
    sess: &mut AgentSession,
    id: &str,
    cap_id: &str,
    backend_id: &str,
    action: &str,
    params: BTreeMap<String, JsonValue>,
) -> agent_api::BackendExecutionReport {
    let req = AgentRequest::new(
        id,
        AgentOperation::InvokeBackend {
            capability_id: cap_id.to_string(),
            backend_id: Some(backend_id.to_string()),
            action: action.to_string(),
            params,
        },
    );
    let req_wire = req.to_json().expect("serialize request");
    let decoded_req = AgentRequest::from_json(&req_wire).expect("deserialize request");
    let resp = pipe.execute_agent_request(sess, decoded_req);
    let resp_wire = resp.to_json().expect("serialize response");
    let decoded_resp = AgentResponse::from_json(&resp_wire).expect("deserialize response");
    assert_eq!(
        decoded_resp.status, ResponseStatus::Ok,
        "request {id} ({cap_id}/{backend_id}) failed: {:?}",
        decoded_resp.error
    );
    match decoded_resp.payload.expect("payload") {
        ResponsePayload::BackendCompleted(rep) => {
            assert_ne!(
                rep.maturity,
                BackendMaturity::ProductionQualified,
                "backend {cap_id}/{backend_id} must not overclaim ProductionQualified"
            );
            rep
        }
        other => panic!("unexpected payload: {other:?}"),
    }
}

#[test]
fn stage6_unified_capability_pipeline_dispatches_all_acquired_backends() {
    let pipe = CapabilityPipeline::new();
    let reg = pipe.capabilities();

    // Ensure honest maturity across every registered backend.
    for (cap_id, b) in reg.all_backends() {
        assert_ne!(
            b.maturity,
            BackendMaturity::ProductionQualified,
            "capability {cap_id} backend {} overclaimed ProductionQualified",
            b.id
        );
    }

    let mut sess = AgentSession::new(PolicyBudget::default());

    // Configure a scene entity + material + light for CPU ray-tracing backends.
    assert_eq!(
        pipe.execute_agent_request(
            &mut sess,
            AgentRequest::new(
                "scene-1",
                AgentOperation::ConfigureScene {
                    entity_id: "test_block".into(),
                    role: "hero".into(),
                    position: [0.0, 0.6, 0.0],
                    scale: [1.0, 1.0, 1.0],
                    rotation_deg: [0.0, 0.0, 0.0],
                    visible: true,
                },
            ),
        )
        .status,
        ResponseStatus::Ok
    );

    // 1. Numerics: faer + rustfft + nedo fairing
    let mut faer_params = BTreeMap::new();
    faer_params.insert("size".into(), JsonValue::Int(8));
    let faer_rep = dispatch_json(
        &pipe,
        &mut sess,
        "num-faer",
        "numerics.compute",
        "faer",
        "solve_linear",
        faer_params,
    );
    assert!(faer_rep.metrics["sparse_residual_l2"] < 1e-11);
    assert!(faer_rep.metrics["dense_sparse_max_diff"] < 1e-11);

    let mut fft_params = BTreeMap::new();
    fft_params.insert("size".into(), JsonValue::Int(96));
    let fft_rep = dispatch_json(
        &pipe,
        &mut sess,
        "num-fft",
        "numerics.compute",
        "rustfft",
        "fft_roundtrip",
        fft_params,
    );
    assert_eq!(fft_rep.metrics["fft_len"], 96.0);
    assert!(fft_rep.metrics["roundtrip_max_err"] < 1e-11);
    assert_eq!(fft_rep.metrics["peak_bin"], 3.0);

    let mut nedo_params = BTreeMap::new();
    nedo_params.insert("size".into(), JsonValue::Int(8));
    nedo_params.insert("iters".into(), JsonValue::Int(60));
    nedo_params.insert("stiff_ratio".into(), JsonValue::Float(10.0));
    let nedo_rep = dispatch_json(
        &pipe,
        &mut sess,
        "num-nedo",
        "numerics.compute",
        "nedo_fairing",
        "mesh_fairing",
        nedo_params,
    );
    assert!(nedo_rep.metrics["nedo_energy"] < nedo_rep.metrics["initial_energy"]);
    assert!(nedo_rep.metrics["nedo_grad_rms"] < 1e-2);

    // 2. AssetDb: rkyv + lz4_flex snapshot
    let mut rkyv_params = BTreeMap::new();
    rkyv_params.insert("nodes".into(), JsonValue::Int(24));
    rkyv_params.insert(
        "output_uri".into(),
        JsonValue::String("assetdb://snapshots/stage6_graph.bsdc".into()),
    );
    let rkyv_rep = dispatch_json(
        &pipe,
        &mut sess,
        "adb-rkyv",
        "asset_db.query",
        "rkyv_lz4",
        "snapshot_roundtrip",
        rkyv_params,
    );
    assert_eq!(rkyv_rep.metrics["node_count"], 24.0);
    assert_eq!(rkyv_rep.metrics["archived_nodes"], 24.0);
    assert_eq!(rkyv_rep.metrics["snapshot_node_match"], 1.0);
    assert!(rkyv_rep.metrics["compressed_bytes"] > 0.0);
    assert!(
        sess.doc
            .db
            .get_by_uri("assetdb://snapshots/stage6_graph.bsdc")
            .is_some()
    );

    // 3. Geometry: spatial_tree + robust + meshopt
    let mesh_rep = dispatch_json(
        &pipe,
        &mut sess,
        "geo-mesh",
        "geometry.mesh_ops",
        "spatial_tree",
        "spatial_query",
        BTreeMap::new(),
    );
    assert!(mesh_rep.metrics["triangle_count"] >= 12.0);
    assert_eq!(mesh_rep.metrics["ray_hit"], 1.0);
    assert!(mesh_rep.metrics["ray_toi"] > 0.0);
    assert_eq!(mesh_rep.metrics["contact_found"], 1.0);

    let robust_rep = dispatch_json(
        &pipe,
        &mut sess,
        "geo-robust",
        "geometry.mesh_ops",
        "robust",
        "exact_predicates",
        BTreeMap::new(),
    );
    assert_eq!(robust_rep.metrics["orient2d"], 1.0);
    assert_eq!(robust_rep.metrics["incircle"], 1.0);
    assert_eq!(robust_rep.metrics["point_in_tet"], 1.0);

    let meshopt_rep = dispatch_json(
        &pipe,
        &mut sess,
        "geo-meshopt",
        "geometry.mesh_ops",
        "meshopt",
        "optimize_simplify_meshlets",
        BTreeMap::new(),
    );
    assert!(meshopt_rep.metrics["source_tris"] > 20.0);
    assert!(meshopt_rep.metrics["simplified_tris"] < meshopt_rep.metrics["source_tris"]);
    assert!(meshopt_rep.metrics["meshlet_count"] >= 1.0);

    // 4. Path-tracer CPU RT: StudioBvh + Embree4
    let mut bvh_params = BTreeMap::new();
    bvh_params.insert("width".into(), JsonValue::Int(16));
    bvh_params.insert("height".into(), JsonValue::Int(16));
    bvh_params.insert("samples_per_pixel".into(), JsonValue::Int(2));
    bvh_params.insert(
        "output_uri".into(),
        JsonValue::String("renders/stage6_bvh.hdr".into()),
    );
    let bvh_rep = dispatch_json(
        &pipe,
        &mut sess,
        "rt-bvh",
        "rendering.invoke_headless",
        "studio_bvh",
        "trace_rt_scene",
        bvh_params,
    );
    assert!(bvh_rep.metrics["total_rays"] >= 256.0);
    assert_eq!(bvh_rep.details["active_backend"], "StudioBvh CPU");

    if path_tracer::embree_rt::EmbreeApi::load_default().is_ok() {
        let mut emb_params = BTreeMap::new();
        emb_params.insert("width".into(), JsonValue::Int(16));
        emb_params.insert("height".into(), JsonValue::Int(16));
        emb_params.insert("samples_per_pixel".into(), JsonValue::Int(2));
        emb_params.insert(
            "output_uri".into(),
            JsonValue::String("renders/stage6_embree.hdr".into()),
        );
        let emb_rep = dispatch_json(
            &pipe,
            &mut sess,
            "rt-embree",
            "rendering.invoke_headless",
            "embree4",
            "trace_rt_scene",
            emb_params,
        );
        assert!(emb_rep.metrics["total_rays"] >= 256.0);
        assert_eq!(emb_rep.details["active_backend"], "Intel Embree 4.5.0 CPU");
    }

    // 5. Code Intelligence: tree-sitter CST + SemanticIndex
    let mut cst_params = BTreeMap::new();
    cst_params.insert("language".into(), JsonValue::String("rust".into()));
    cst_params.insert("apply_incremental_edit".into(), JsonValue::Bool(true));
    let cst_rep = dispatch_json(
        &pipe,
        &mut sess,
        "ci-cst",
        "code_intel.analyze",
        "tree_sitter_cst",
        "parse_cst",
        cst_params,
    );
    assert_eq!(cst_rep.metrics["error_count"], 0.0);
    assert!(cst_rep.metrics["fold_count"] >= 1.0);
    assert_eq!(cst_rep.details["root_kind"], "source_file");

    let idx_rep = dispatch_json(
        &pipe,
        &mut sess,
        "ci-idx",
        "code_intel.analyze",
        "tree_sitter_index",
        "index_symbols",
        BTreeMap::new(),
    );
    assert!(idx_rep.metrics["definition_count"] >= 3.0);
    assert!(idx_rep.metrics["dead_fn_count"] >= 1.0);

    // 6. NodeGraph: wasmi sandbox
    let mut wasm_params = BTreeMap::new();
    wasm_params.insert("a".into(), JsonValue::Float(3.5));
    wasm_params.insert("b".into(), JsonValue::Float(1.25));
    let wasm_rep = dispatch_json(
        &pipe,
        &mut sess,
        "ng-wasm",
        "nodegraph.execute_wasm",
        "wasmi_sandbox",
        "eval_node",
        wasm_params,
    );
    assert!((wasm_rep.metrics["result_f64"] - 8.25).abs() < 1e-12);
    assert_eq!(wasm_rep.details["sandbox"], "wasmi");

    // 7. Physics: Rapier3d + BuiltinPgs + NedoSoftBodyBackend + Pure XPBD
    let mut rb_params = BTreeMap::new();
    rb_params.insert("steps".into(), JsonValue::Int(24));
    rb_params.insert("drop_height_m".into(), JsonValue::Float(2.0));
    let rapier_rep = dispatch_json(
        &pipe,
        &mut sess,
        "phys-rapier",
        "physics.rigid_body",
        "rapier3d",
        "step_drop",
        rb_params.clone(),
    );
    let pgs_rep = dispatch_json(
        &pipe,
        &mut sess,
        "phys-pgs",
        "physics.rigid_body",
        "builtin_pgs",
        "step_drop",
        rb_params,
    );
    assert!(rapier_rep.metrics["final_y_m"] < 2.0);
    assert!((rapier_rep.metrics["final_y_m"] - pgs_rep.metrics["final_y_m"]).abs() < 0.05);

    let nedo_sb_rep = dispatch_json(
        &pipe,
        &mut sess,
        "phys-nedo-sb",
        "physics.soft_body",
        "nedo_soft_body",
        "step_frame",
        BTreeMap::new(),
    );
    assert_eq!(nedo_sb_rep.metrics["substeps_run"], 2.0);
    assert_eq!(nedo_sb_rep.details["tier_label"], "cpu:fp32");

    let xpbd_rep = dispatch_json(
        &pipe,
        &mut sess,
        "phys-xpbd",
        "physics.soft_body",
        "pure_xpbd",
        "validate_profile",
        BTreeMap::new(),
    );
    assert_eq!(xpbd_rep.metrics["pure_xpbd_ablation_disabled"], 1.0);

    // 8. FEM: DirectFactor + fem::nonlinear
    let fem_df_rep = dispatch_json(
        &pipe,
        &mut sess,
        "fem-df",
        "simulation.fem",
        "fem_direct_factor",
        "solve_linear_and_reuse",
        BTreeMap::new(),
    );
    assert!(fem_df_rep.metrics["tet_max_disp_m"] > 0.0);
    assert!((fem_df_rep.metrics["multi_loadcase_ratio"] - 2.0).abs() < 1e-9);

    let fem_nl_rep = dispatch_json(
        &pipe,
        &mut sess,
        "fem-nl",
        "simulation.fem",
        "fem_nonlinear_nedo",
        "solve_hyperelastic",
        BTreeMap::new(),
    );
    assert!(fem_nl_rep.metrics["min_tet_jacobian"] > 0.0);
    assert!(fem_nl_rep.metrics["max_disp_m"] > 0.0);
    assert!(fem_nl_rep.metrics["final_energy"] < fem_nl_rep.metrics["initial_energy"]);
    assert!(fem_nl_rep.metrics["final_grad_rms"] < fem_nl_rep.metrics["initial_grad_rms"]);

    // 9. Direct Desktop Studio typed helpers + dispatch_backend API
    let direct = pipe
        .dispatch_backend(
            &mut sess,
            "numerics.compute",
            Some("faer"),
            "solve_linear",
            BTreeMap::new(),
        )
        .expect("direct dispatch_backend");
    assert_eq!(direct.backend_id, "faer");

    let rb_direct = execute_real_rigid_body_sim_with_backend(
        &GameRigidBodyDesc {
            part_id: "direct_box".into(),
            source_asset: asset_db::AssetId(0),
            unit: LengthUnit::Meters,
            up_axis: UpAxis::YUp,
            mass_kg: 10.0,
            center_of_mass: [0.0; 3],
            half_extents_m: [0.2, 0.2, 0.2],
            inertia_diag: [0.2, 0.2, 0.2],
            inertia_off_diag: [0.0; 3],
            friction_coeff: 0.5,
            restitution_coeff: 0.2,
            yield_strength_pa: 2.5e8,
            fem_safety_factor: None,
            mesh_triangles: 12,
        },
        1.5,
        15,
        1.0 / 60.0,
        RigidBackend::Rapier3d,
    )
    .expect("direct rapier3d");
    assert!(rb_direct.final_y_m < 1.5);

    let mut nl_mat = MaterialSpec::structural_steel();
    nl_mat.youngs_modulus_pa = 2.0e6;
    nl_mat.poisson_ratio = 0.35;
    let nl_res = execute_real_fem_nonlinear(
        [0.4, 0.1, 0.1],
        &nl_mat,
        -120.0,
        HyperelasticModel::StableNeoHookean,
    )
    .expect("direct nonlinear fem");
    assert!(nl_res.min_tet_jacobian > 0.0);

    let sb_res = execute_real_soft_body_nedo(5, 5, NedoExecMode::Cpu).expect("direct soft-body");
    assert_eq!(sb_res.substeps_run, 2);

    // 10. Policy denial enforcement for InvokeBackend
    sess.set_capability_policy(CapabilityPolicy {
        allow_generative_enhancement: false,
        denied_capabilities: vec!["nodegraph.execute_wasm".into()],
    });
    let denied_resp = pipe.execute_agent_request(
        &mut sess,
        AgentRequest::new(
            "wasm-denied",
            AgentOperation::InvokeBackend {
                capability_id: "nodegraph.execute_wasm".into(),
                backend_id: Some("wasmi_sandbox".into()),
                action: "eval_node".into(),
                params: BTreeMap::new(),
            },
        ),
    );
    assert_eq!(denied_resp.status, ResponseStatus::Error);
    assert_eq!(denied_resp.error.unwrap().code, "policy_denied");
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[test]
fn capability_pipeline_wave7a_security_bounds_and_strict_param_validation() {
    let pipe = CapabilityPipeline::new();
    let mut sess = AgentSession::new(PolicyBudget::default());

    // 1. Unknown parameter key must return explicit ValidationFailed error naming the key.
    let mut unknown_p = BTreeMap::new();
    unknown_p.insert("bogus_key".to_string(), JsonValue::Int(1));
    let err = pipe
        .dispatch_backend(&mut sess, "numerics.compute", Some("faer"), "solve_linear", unknown_p)
        .unwrap_err();
    assert!(
        err.to_string().contains("bogus_key"),
        "expected error naming unknown key, got: {err}"
    );

    // 2. Mistyped parameter must fail strictly instead of falling back silently.
    let mut bad_type = BTreeMap::new();
    bad_type.insert("size".to_string(), JsonValue::String("not-an-int".into()));
    let err = pipe
        .dispatch_backend(&mut sess, "numerics.compute", Some("faer"), "solve_linear", bad_type)
        .unwrap_err();
    assert!(
        err.to_string().contains("size"),
        "expected error naming mistyped key, got: {err}"
    );

    // 3. Non-finite floats (NaN / +Inf / -Inf) must be rejected on all float parameters.
    for (cap, backend, action, key, val) in [
        ("nodegraph.execute_wasm", "wasmi_sandbox", "eval_node", "a", f64::NAN),
        ("nodegraph.execute_wasm", "wasmi_sandbox", "eval_node", "b", f64::INFINITY),
        ("physics.rigid_body", "builtin_pgs", "step_drop", "drop_height_m", f64::NAN),
        ("physics.rigid_body", "builtin_pgs", "step_drop", "dt_s", f64::INFINITY),
        ("physics.rigid_body", "builtin_pgs", "step_drop", "dt_s", f64::NEG_INFINITY),
        ("numerics.compute", "nedo_fairing", "mesh_fairing", "stiff_ratio", f64::NAN),
    ] {
        let mut p = BTreeMap::new();
        p.insert(key.to_string(), JsonValue::Float(val));
        let err = pipe
            .dispatch_backend(&mut sess, cap, Some(backend), action, p)
            .unwrap_err();
        assert!(
            err.to_string().contains(key),
            "expected error rejecting non-finite '{key}', got: {err}"
        );
    }

    // 4. WASM fuel bounds: 0 and > MAX_WASM_FUEL_CEILING must be rejected.
    for bad_fuel in [0_i64, (MAX_WASM_FUEL_CEILING as i64) + 1] {
        let mut p = BTreeMap::new();
        p.insert("max_fuel".to_string(), JsonValue::Int(bad_fuel));
        let err = pipe
            .dispatch_backend(
                &mut sess,
                "nodegraph.execute_wasm",
                Some("wasmi_sandbox"),
                "eval_node",
                p,
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("max_fuel"),
            "expected error rejecting max_fuel={bad_fuel}, got: {err}"
        );
    }

    // 5. WASM payload size cap: > MAX_WASM_PAYLOAD_BYTES (262_144) must be rejected.
    let oversized_hex = "00".repeat(MAX_WASM_PAYLOAD_BYTES + 1);
    let mut p_big = BTreeMap::new();
    p_big.insert("wasm_hex".to_string(), JsonValue::String(oversized_hex));
    let err = pipe
        .dispatch_backend(
            &mut sess,
            "nodegraph.execute_wasm",
            Some("wasmi_sandbox"),
            "eval_node",
            p_big,
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("MAX_WASM_PAYLOAD_BYTES"),
        "expected oversized payload rejection, got: {err}"
    );

    // 6. WASM memory cap parameter > MAX_WASM_MEMORY_BYTES (16 MiB) must be rejected.
    let mut p_mem = BTreeMap::new();
    p_mem.insert(
        "max_memory_bytes".to_string(),
        JsonValue::Int((MAX_WASM_MEMORY_BYTES + 1) as i64),
    );
    let err = pipe
        .dispatch_backend(
            &mut sess,
            "nodegraph.execute_wasm",
            Some("wasmi_sandbox"),
            "eval_node",
            p_mem,
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("max_memory_bytes"),
        "expected memory cap rejection, got: {err}"
    );

    // 7. Infinite-loop WASM module must trap deterministically via fuel exhaustion.
    let inf_loop_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + v1
        0x01, 0x07, 0x01, 0x60, 0x02, 0x7c, 0x7c, 0x01, 0x7c, // (f64, f64) -> f64
        0x03, 0x02, 0x01, 0x00, // func 0 -> type 0
        0x07, 0x08, 0x01, 0x04, b'e', b'v', b'a', b'l', 0x00, 0x00, // export "eval"
        0x0a, 0x12, 0x01, 0x10, 0x00, // code: 1 body, 16 bytes, 0 locals
        0x03, 0x40, // loop (void)
        0x0c, 0x00, // br 0
        0x0b, // end loop
        0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // f64.const 0.0
        0x0b, // end func
    ];
    let mut p_loop = BTreeMap::new();
    p_loop.insert(
        "wasm_hex".to_string(),
        JsonValue::String(hex_encode(inf_loop_wasm)),
    );
    p_loop.insert("max_fuel".to_string(), JsonValue::Int(500));
    let err = pipe
        .dispatch_backend(
            &mut sess,
            "nodegraph.execute_wasm",
            Some("wasmi_sandbox"),
            "eval_node",
            p_loop,
        )
        .unwrap_err();
    assert!(
        err.to_string().to_ascii_lowercase().contains("fuel"),
        "expected OutOfFuel trap on infinite-loop WASM, got: {err}"
    );

    // 8. OOM WASM module declaring 257 pages (> 16 MiB) must be rejected by StoreLimits.
    let oom_wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + v1
        0x01, 0x07, 0x01, 0x60, 0x02, 0x7c, 0x7c, 0x01, 0x7c, // (f64, f64) -> f64
        0x03, 0x02, 0x01, 0x00, // func 0 -> type 0
        0x05, 0x04, 0x01, 0x00, 0x81, 0x02, // memory 0: min 257 pages (16,448 KiB > 16 MiB)
        0x07, 0x08, 0x01, 0x04, b'e', b'v', b'a', b'l', 0x00, 0x00, // export "eval"
        0x0a, 0x0d, 0x01, 0x0b, 0x00, // code: 1 body, 11 bytes, 0 locals
        0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // f64.const 0.0
        0x0b, // end func
    ];
    let mut p_oom = BTreeMap::new();
    p_oom.insert(
        "wasm_hex".to_string(),
        JsonValue::String(hex_encode(oom_wasm)),
    );
    let err = pipe
        .dispatch_backend(
            &mut sess,
            "nodegraph.execute_wasm",
            Some("wasmi_sandbox"),
            "eval_node",
            p_oom,
        )
        .unwrap_err();
    assert!(
        err.to_string().to_ascii_lowercase().contains("memory")
            || err.to_string().to_ascii_lowercase().contains("limit"),
        "expected memory limit rejection on OOM WASM, got: {err}"
    );
}

#[test]
fn provider_registry_deterministic_selection_and_honest_maturity() {
    use agent_api::AgentError;

    let pipe = CapabilityPipeline::new();
    let reg = pipe.capabilities();
    let preg = pipe.provider_registry();

    // GAP-08 registered the four Studio UI pipelines (one provider each).
    assert_eq!(reg.capabilities.len(), 19);
    assert_eq!(preg.capability_count(), 13);
    assert_eq!(preg.len(), 24);

    for prov in preg.providers() {
        assert_ne!(
            prov.contract().backend.maturity,
            BackendMaturity::ProductionQualified,
            "provider {}/{} must not overclaim ProductionQualified",
            prov.capability_id(),
            prov.backend_id()
        );
    }

    // Deterministic default selection: highest maturity, tie-broken lexicographically by backend_id.
    let expected_defaults = [
        ("asset_db.query", "bsdb_v1"),
        ("cad.brep_solid_and_export", "brep_kernel"),
        ("code_intel.analyze", "tree_sitter_cst"),
        ("dcc.physics_pathtrace_export", "path_tracer_cpu"),
        ("eda.pcb_drc_and_fab", "eda_pcb"),
        ("geometry.mesh_ops", "meshopt"),
        ("nodegraph.execute_wasm", "wasmi_sandbox"),
        ("numerics.compute", "faer"),
        ("physics.rigid_body", "builtin_pgs"),
        ("physics.soft_body", "pure_xpbd"),
        ("rendering.invoke_headless", "bvh_reference"),
        ("sim.fem_elasticity_solve", "fem_tet_linear"),
        ("simulation.fem", "fem_direct_factor"),
    ];

    let mut sess = AgentSession::new(PolicyBudget::default());
    for (cap_id, expected_bid) in expected_defaults {
        let selected = preg.select(cap_id, None).expect("default provider");
        assert_eq!(
            selected.backend_id(),
            expected_bid,
            "unexpected deterministic selection for {cap_id}"
        );
        let resolved = pipe
            .resolve_backend(&reg, cap_id, None)
            .expect("resolve_backend");
        assert_eq!(resolved.id, expected_bid);

        let rep = pipe
            .dispatch_backend(&mut sess, cap_id, None, "default_dispatch", BTreeMap::new())
            .expect("dispatch default provider");
        assert_eq!(rep.backend_id, expected_bid);
    }

    // Unknown requested backend must fail closed (never silently fall back).
    let err = pipe
        .resolve_backend(&reg, "numerics.compute", Some("nonexistent_backend"))
        .unwrap_err();
    assert!(matches!(err, AgentError::UnsupportedCapability(_)));

    // Additional strict validation controls across providers.
    let mut bad_dt = BTreeMap::new();
    bad_dt.insert("dt_s".to_string(), JsonValue::Float(0.0));
    let err = pipe
        .dispatch_backend(
            &mut sess,
            "physics.rigid_body",
            Some("builtin_pgs"),
            "step_drop",
            bad_dt,
        )
        .unwrap_err();
    assert!(err.to_string().contains("dt_s"), "got: {err}");

    let mut bad_seed = BTreeMap::new();
    bad_seed.insert("seed".to_string(), JsonValue::Int(i64::from(u32::MAX) + 1));
    let err = pipe
        .dispatch_backend(
            &mut sess,
            "rendering.invoke_headless",
            Some("bvh_reference"),
            "render_candidate",
            bad_seed,
        )
        .unwrap_err();
    assert!(err.to_string().contains("seed"), "got: {err}");

    let mut bad_lang = BTreeMap::new();
    bad_lang.insert("language".to_string(), JsonValue::String("cobol".into()));
    let err = pipe
        .dispatch_backend(
            &mut sess,
            "code_intel.analyze",
            Some("tree_sitter_cst"),
            "parse_cst",
            bad_lang,
        )
        .unwrap_err();
    assert!(err.to_string().contains("language"), "got: {err}");

    let mut bad_model = BTreeMap::new();
    bad_model.insert("model".to_string(), JsonValue::String("bogus_model".into()));
    let err = pipe
        .dispatch_backend(
            &mut sess,
            "simulation.fem",
            Some("fem_nonlinear_nedo"),
            "solve_hyperelastic",
            bad_model,
        )
        .unwrap_err();
    assert!(err.to_string().contains("model"), "got: {err}");
}

#[test]
fn capability_contract_spec_json_matches_live_pipeline_export() {
    let pipe = CapabilityPipeline::new();
    let exported = pipe
        .export_contract_spec_json()
        .expect("export CAPABILITY_CONTRACT_SPEC json");
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let forge_root = manifest_dir
        .parent()
        .expect("desktop-studio is under host")
        .parent()
        .expect("host is under the Forge workspace root");
    let spec_path = forge_root.join("docs/stage7/CAPABILITY_CONTRACT_SPEC.json");
    let on_disk = std::fs::read_to_string(&spec_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", spec_path.display()))
        .replace("\r\n", "\n");
    assert_eq!(
        on_disk.trim_end(),
        exported.trim_end(),
        "docs/stage7/CAPABILITY_CONTRACT_SPEC.json drifted from live CapabilityPipeline export"
    );
}
