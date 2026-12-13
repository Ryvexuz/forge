use std::collections::BTreeMap;

use agent_api::{
    AgentOperation, AgentRequest, AgentSession, CapabilityPolicy, FidelityMode, JsonValue,
    PermissionScope, PolicyBudget, ResponsePayload, ResponseStatus, to_json_canonical,
};
use desktop_studio::CapabilityPipeline;

const CAP: &str = "asset_db.query";
const SNAP: &str = "rkyv_lz4";
const ACTION: &str = "snapshot_roundtrip";
const URI: &str = "assetdb://snapshots/test.bsdc";

fn render(aovs: &[&str]) -> AgentRequest {
    AgentRequest::new(
        "beauty",
        AgentOperation::InvokeRender {
            output_uri: "renders/original.hdr".into(),
            width: 8,
            height: 8,
            samples_per_pixel: 1,
            aovs: aovs.iter().map(|s| (*s).into()).collect(),
            seed: 42,
        },
    )
}

#[test]
fn api01_unavailable_aov_cannot_publish_a_partial_render() {
    let pipe = CapabilityPipeline::new();
    for channels in [
        &["normal", "typo"][..],
        &["variance"],
        &["albedo", "albedo"],
    ] {
        let mut s = AgentSession::new(PolicyBudget::default());
        let r = pipe.execute_agent_request(&mut s, render(channels));
        assert_eq!(s.doc.db.asset_count(), 0, "{channels:?}");
        assert_eq!(r.status, ResponseStatus::Error);
        assert!(r.error.unwrap().message.contains("aov"));
    }
    let mut s = AgentSession::new(PolicyBudget::default());
    let r = pipe.execute_agent_request(&mut s, render(&["beauty", "radiance"]));
    assert_eq!(r.status, ResponseStatus::Ok);
    let original = s.doc.db.get_by_uri("renders/original.hdr").unwrap();
    for name in ["beauty", "radiance"] {
        let uri = format!("renders/original.hdr.aov.{name}");
        let plane = s.doc.db.get_by_uri(&uri).unwrap();
        assert_eq!(plane.payload, original.payload);
        assert_eq!(s.doc.db.dependencies(plane.id), [original.id]);
    }
}

#[test]
fn api01_unknown_upscaler_never_publishes_lanczos_as_another_algorithm() {
    let pipe = CapabilityPipeline::new();
    let mut s = AgentSession::new(PolicyBudget::default());
    let r = pipe.execute_agent_request(&mut s, render(&["albedo", "normal"]));
    assert_eq!(r.status, ResponseStatus::Ok);
    assert_eq!(s.doc.db.asset_count(), 3);
    let enhance = |name: &str, mode: FidelityMode| {
        AgentRequest::new(
            "upscale",
            AgentOperation::InvokeEnhancement {
                input_uri: "renders/original.hdr".into(),
                output_uri: format!("renders/{name}.hdr"),
                scale_factor: 2,
                fidelity_mode: mode,
                algorithm: name.into(),
                denoise: false,
            },
        )
    };
    s.set_capability_policy(CapabilityPolicy {
        allow_generative_enhancement: true,
        ..Default::default()
    });
    let before = s.doc.db.records().cloned().collect::<Vec<_>>();
    for req in [
        enhance("misnamed", FidelityMode::FaithfulReconstruction),
        enhance("neural_gated", FidelityMode::GenerativeEnhancement),
    ] {
        let r = pipe.execute_agent_request(&mut s, req);
        assert_eq!(s.doc.db.records().cloned().collect::<Vec<_>>(), before);
        assert_eq!(r.status, ResponseStatus::Error);
        assert!(r.error.unwrap().message.contains("algorithm"));
    }
    for (name, alias) in [
        ("edge_directed", "edge"),
        ("mitchell_netravali", "mitchell"),
        ("lanczos3", "Lanczos3"),
    ] {
        for key in [name, alias] {
            let r = pipe
                .execute_agent_request(&mut s, enhance(key, FidelityMode::FaithfulReconstruction));
            assert_eq!(r.status, ResponseStatus::Ok, "{key}: {:?}", r.error);
        }
        let output = |n: &str| s.doc.db.get_by_uri(&format!("renders/{n}.hdr")).unwrap();
        assert_eq!(output(name).payload, output(alias).payload);
    }
}

fn snapshot(cap: &str, backend: &str, action: &str) -> AgentRequest {
    AgentRequest::new(
        "snapshot",
        AgentOperation::InvokeBackend {
            capability_id: cap.into(),
            backend_id: Some(backend.into()),
            action: action.into(),
            params: BTreeMap::from([("output_uri".into(), JsonValue::String(URI.into()))]),
        },
    )
}

#[test]
fn api01_unknown_actions_do_not_replace_snapshots() {
    let pipe = CapabilityPipeline::new();
    let mut session = AgentSession::new(PolicyBudget::default());
    let w = pipe.execute_agent_request(&mut session, snapshot(CAP, SNAP, ACTION));
    assert_eq!(w.status, ResponseStatus::Ok);
    assert_eq!(w.request_id, "snapshot");
    let record = session.doc.db.get_by_uri(URI).unwrap().clone();
    let Some(ResponsePayload::BackendCompleted(r)) = w.payload else {
        panic!("missing result")
    };
    assert_eq!(r.details["sha256"], asset_db::sha256_hex(&record.payload));
    for mut req in [
        snapshot("missing", SNAP, ACTION),
        snapshot(CAP, "no-such-backend", ACTION),
        snapshot(CAP, SNAP, "snapshot_roundtri"),
        snapshot(CAP, SNAP, "count_assets"),
        snapshot(CAP, SNAP, "default_dispatch"),
        snapshot(CAP, SNAP, " "),
    ] {
        if let AgentOperation::InvokeBackend { params, .. } = &mut req.operation {
            params.insert("nodes".into(), JsonValue::Int(8));
        }
        let decoded = AgentRequest::from_json(&req.to_json().unwrap()).unwrap();
        let r = pipe.execute_agent_request(&mut session, decoded);
        assert_eq!(session.doc.db.get_by_uri(URI), Some(&record), "{req:?}");
        assert_eq!(session.doc.db.asset_count(), 1);
        assert_eq!(r.status, ResponseStatus::Error, "{req:?}");
        assert!(r.payload.is_none());
        assert_eq!(r.request_id, "snapshot");
    }
}

#[test]
fn api01_direct_call_rejects_an_invalid_action_before_dispatch() {
    let pipe = CapabilityPipeline::new();
    let mut s = AgentSession::new(PolicyBudget::default());
    let reply = pipe.dispatch_backend(&mut s, CAP, Some(SNAP), "nonsense", BTreeMap::new());
    assert_eq!(s.doc.db.asset_count(), 0);
    let err = reply.unwrap_err().to_string();
    assert!(err.contains("action"), "{err}");
    for uri in ["", "  ", "snapshot\0invalid"] {
        let params = BTreeMap::from([("output_uri".into(), JsonValue::String(uri.into()))]);
        let err = pipe
            .dispatch_backend(&mut s, CAP, Some(SNAP), ACTION, params)
            .unwrap_err();
        assert!(err.to_string().contains("output_uri"), "{err}");
        assert_eq!(s.doc.db.asset_count(), 0);
    }
}

#[test]
fn api01_snapshot_scope_matches_real_write_and_count_remains_read_only() {
    let pipe = CapabilityPipeline::new();
    let registry = pipe.provider_registry();
    let count = registry.select(CAP, Some("bsdb_v1")).unwrap().contract();
    let snap = registry.select(CAP, Some(SNAP)).unwrap().contract();
    assert_eq!(count.permission.scope, PermissionScope::ReadOnly);
    assert_eq!(snap.permission.scope, PermissionScope::SceneMutate);
    assert!(
        !snap
            .permission
            .allowed_modes
            .iter()
            .any(|m| m == "read_only")
    );
    assert_eq!(
        pipe.capabilities().get(CAP).unwrap().permission.scope,
        PermissionScope::SceneMutate
    );

    let mut s = AgentSession::new(PolicyBudget::default());
    let mut request = snapshot(CAP, SNAP, ACTION);
    request.dry_run = true;
    let r = pipe.execute_agent_request(&mut s, request);
    assert_eq!(r.status, ResponseStatus::Ok);
    assert_eq!(s.doc.db.asset_count(), 0);
    s.set_capability_policy(CapabilityPolicy {
        denied_capabilities: vec![CAP.into()],
        ..Default::default()
    });
    let denied = pipe.execute_agent_request(&mut s, snapshot(CAP, SNAP, ACTION));
    assert_eq!(denied.error.unwrap().code, "policy_denied");
    assert_eq!(s.doc.db.asset_count(), 0);
    s.set_capability_policy(CapabilityPolicy::default());
    let r = pipe.execute_agent_request(&mut s, snapshot(CAP, SNAP, ACTION));
    assert_eq!(r.status, ResponseStatus::Ok);
    let before = s.doc.db.get_by_uri(URI).unwrap().clone();
    let r = pipe
        .dispatch_backend(&mut s, CAP, None, "count_assets", BTreeMap::new())
        .unwrap();
    assert_eq!(r.metrics["asset_count"], 1.);
    assert_eq!(s.doc.db.get_by_uri(URI), Some(&before));
}

#[test]
fn api01_descriptors_are_distinct_from_live_provider_results() {
    let pipe = CapabilityPipeline::new();
    let registry = pipe.provider_registry();
    println!(
        "API01_CONTRACT_BEGIN\n{}\nAPI01_CONTRACT_END",
        pipe.export_contract_spec_json().unwrap()
    );
    for schema in pipe.parameter_schemas() {
        for p in schema.params {
            let mut map = BTreeMap::new();
            map.insert(
                "pipeline_id".into(),
                JsonValue::String(schema.pipeline_id.into()),
            );
            map.insert(
                "studio".into(),
                JsonValue::String(format!("{:?}", schema.studio)),
            );
            map.insert("field".into(), p.to_agent_param_spec().to_json_value());
            map.insert(
                "widget".into(),
                JsonValue::String(format!("{:?}", p.widget)),
            );
            map.insert("default".into(), JsonValue::String(p.default_value.into()));
            println!(
                "API01_UI={}",
                to_json_canonical(&JsonValue::Object(map)).unwrap()
            );
        }
    }
    assert!(!registry.is_empty());
    for provider in registry.providers() {
        let c = provider.contract();
        assert!(!c.actions.is_empty());
        for action in &c.actions {
            let mut s = AgentSession::new(PolicyBudget::default());
            let req = AgentRequest::new(
                "api01",
                AgentOperation::InvokeBackend {
                    capability_id: c.capability_id.clone(),
                    backend_id: Some(c.backend_id.clone()),
                    action: action.clone(),
                    params: BTreeMap::new(),
                },
            );
            let decoded = AgentRequest::from_json(&req.to_json().unwrap()).unwrap();
            let resp = pipe.execute_agent_request(&mut s, decoded);
            println!("API01_RESULT={} {}", c.backend_id, resp.to_json().unwrap());
            assert_eq!(resp.request_id, "api01");
            if c.backend_id == "embree4"
                && path_tracer::embree_rt::EmbreeApi::load_default().is_err()
            {
                assert_eq!(resp.error.unwrap().code, "unsupported_capability");
                assert_eq!(s.doc.db.asset_count(), 0);
                continue;
            }
            let Some(ResponsePayload::BackendCompleted(r)) = resp.payload else {
                panic!("{action}: {:?}", resp.error)
            };
            assert_eq!(r.capability_id, c.capability_id);
            assert_eq!(r.backend_id, c.backend_id);
            assert_eq!(&r.action, action);
            if c.backend_id == "embree4" {
                assert!(r.details["active_backend"].contains("Embree"));
            }
            if let Some(uri) = r.output_uri {
                let record = s.doc.db.get_by_uri(&uri).expect("reported URI must exist");
                assert_eq!(r.details["sha256"], asset_db::sha256_hex(&record.payload));
            } else {
                assert_eq!(s.doc.db.asset_count(), 0);
                assert!(!r.metrics.is_empty() || !r.details.is_empty());
            }
        }
    }
}
