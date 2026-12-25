//! Exercise the checked-in catalog through typed dispatch and the real Studio JSON-RPC server.
//! A registered descriptor alone does not make a backend callable through capability.invoke.
use agent_api::{
    AgentError, AgentOperation, AgentRequest, AgentSession, BackendExecutionReport,
    BackendMaturity, CapabilityContract, JsonValue as J, PermissionScope, PolicyBudget,
    ResponsePayload,
    mcp::{INTERNAL_ERROR, json_obj},
    parse_json, to_json_canonical,
};
use desktop_studio::{
    agent_stdio::{AgentGrant, AgentStdioServer, POLICY_DENIED, TOOL_CAPABILITIES, TOOL_INVOKE},
    capability_pipeline::CapabilityPipeline,
};
use std::collections::{BTreeMap, BTreeSet};

fn s(v: &str) -> J {
    J::String(v.into())
}
fn field<'a>(v: &'a J, key: &str) -> &'a J {
    v.get(key)
        .unwrap_or_else(|| panic!("missing {key} in {v:?}"))
}
fn grant() -> AgentGrant {
    let mut grant = AgentGrant::default();
    grant
        .scopes
        .extend([PermissionScope::Compute, PermissionScope::SceneMutate]);
    grant
}
fn rpc(server: &mut AgentStdioServer, method: &str, params: J) -> J {
    let req = json_obj(vec![
        ("jsonrpc", s("2.0")),
        ("id", J::Int(7)),
        ("method", s(method)),
        ("params", params),
    ]);
    let line = server
        .handle_line(&to_json_canonical(&req).unwrap())
        .unwrap();
    let reply = parse_json(&line).expect("JSON-RPC");
    assert_eq!(field(&reply, "id").as_i64(), Some(7));
    reply
}
fn args(cap: &str, backend: &str, action: &str, dry: bool, params: J) -> J {
    json_obj(vec![
        ("capability_id", s(cap)),
        ("backend_id", s(backend)),
        ("action", s(action)),
        ("dry_run", J::Bool(dry)),
        ("params", params),
    ])
}
fn refused(reply: &J, code: i64, reason: &str) {
    let error = field(reply, "error");
    assert_eq!(field(error, "code").as_i64(), Some(code), "{reply:?}");
    assert!(
        field(error, "message").as_str().unwrap().contains(reason),
        "{reply:?}"
    );
    assert!(reply.get("result").is_none());
}
fn completed(reply: &J) -> BackendExecutionReport {
    let payload = field(field(reply, "result"), "payload");
    assert_eq!(field(payload, "kind").as_str(), Some("backend_completed"));
    BackendExecutionReport::from_json_value(field(payload, "report")).unwrap()
}
fn asset_count(server: &mut AgentStdioServer) -> f64 {
    let request = args(
        "asset_db.query",
        "bsdb_v1",
        "count_assets",
        false,
        json_obj(vec![]),
    );
    completed(&rpc(server, TOOL_INVOKE, request)).metrics["asset_count"]
}

fn verify(report: &BackendExecutionReport, c: &CapabilityContract, action: &str) {
    assert_eq!(report.capability_id, c.capability_id);
    assert_eq!(report.backend_id, c.backend_id);
    assert_eq!(report.provider, c.backend.provider);
    assert_eq!(report.maturity, c.backend.maturity);
    assert_eq!(report.action, action);
    assert_eq!(
        report.output_uri.is_some(),
        c.output_shape.produces_output_uri
    );
    assert!(report.metrics.values().all(|v| v.is_finite()), "{report:?}");
    for metric in &c.output_shape.metrics {
        assert!(
            report.metrics.contains_key(&metric.name),
            "{metric:?} {report:?}"
        );
    }
    for detail in &c.output_shape.details {
        assert!(
            report
                .details
                .get(&detail.name)
                .is_some_and(|s| !s.is_empty()),
            "{detail:?} {report:?}"
        );
    }
}

fn exercise(p: &CapabilityPipeline, c: &CapabilityContract, action: &str, scope: PermissionScope) {
    let cap = c.capability_id.as_str();
    let backend = c.backend_id.as_str();
    let request = |dry| args(cap, backend, action, dry, json_obj(vec![]));
    let mut server = AgentStdioServer::new(grant(), false);
    let mut deny = grant();
    deny.budget.denied_commands.insert(cap.into());
    let mut restricted = AgentStdioServer::new(deny, false);
    let mut default = AgentStdioServer::new(AgentGrant::default(), false);
    let mut session = AgentSession::new(PolicyBudget::default());

    // Use a real action that belongs to a different provider, including for single-action domains.
    let neighbor = if action == "solve_linear" {
        "fft_roundtrip"
    } else {
        "solve_linear"
    };
    assert!(!c.actions.iter().any(|a| a == neighbor));
    assert!(matches!(
        p.dispatch_backend(&mut session, cap, Some(backend), neighbor, BTreeMap::new()),
        Err(AgentError::UnsupportedCapability(_))
    ));
    for dry in [true, false] {
        refused(
            &rpc(&mut restricted, TOOL_INVOKE, request(dry)),
            POLICY_DENIED,
            cap,
        );
        let normal = rpc(&mut default, TOOL_INVOKE, request(dry));
        if scope == PermissionScope::ReadOnly {
            verify(&completed(&normal), c, action);
        } else {
            refused(&normal, POLICY_DENIED, scope.as_str());
        }
        let wrong = args(cap, backend, neighbor, dry, json_obj(vec![]));
        refused(
            &rpc(&mut server, TOOL_INVOKE, wrong),
            INTERNAL_ERROR,
            "unsupported_capability",
        );
        for key in std::iter::once("unrecognized_input")
            .chain(c.parameters.first().map(|p| p.spec.name.as_str()))
        {
            let invalid = json_obj(vec![(key, J::Array(vec![]))]);
            assert!(matches!(
                c.validate(invalid.as_object().unwrap()),
                Err(AgentError::ValidationFailed(_))
            ));
            let bad = args(cap, backend, action, dry, invalid);
            refused(&rpc(&mut server, TOOL_INVOKE, bad), INTERNAL_ERROR, key);
        }
    }
    assert_eq!(restricted.commands_used(), 0);
    assert_eq!(server.commands_used(), 0);
    assert_eq!(session.doc.db.asset_count(), 0);
    let mut req = AgentRequest::new(
        "typed",
        AgentOperation::InvokeBackend {
            capability_id: cap.into(),
            backend_id: Some(backend.into()),
            action: action.into(),
            params: BTreeMap::new(),
        },
    );
    req.dry_run = true;
    let dry = p.execute_agent_request(&mut session, req);
    assert_eq!(
        session.doc.db.asset_count(),
        0,
        "{backend} dry run mutated the session"
    );
    let live = p.dispatch_backend(&mut session, cap, Some(backend), action, BTreeMap::new());
    let wire_dry = rpc(&mut server, TOOL_INVOKE, request(true));
    assert_eq!(asset_count(&mut server), 0.0);
    let wire_live = rpc(&mut server, TOOL_INVOKE, request(false));
    if backend == "embree4" && path_tracer::embree_rt::EmbreeApi::load_default().is_err() {
        assert_eq!(dry.error.unwrap().code, "unsupported_capability");
        assert!(matches!(live, Err(AgentError::UnsupportedCapability(_))));
        for reply in [&wire_dry, &wire_live] {
            refused(reply, INTERNAL_ERROR, "unsupported_capability");
        }
        assert_eq!(session.doc.db.asset_count(), 0);
        assert_eq!(asset_count(&mut server), 0.0);
        eprintln!("{cap}/{backend} explicitly unsupported, Embree unavailable");
        return;
    }
    let Some(ResponsePayload::BackendCompleted(typed_dry)) = dry.payload else {
        panic!("{cap}/{backend}: {:?}", dry.error)
    };
    let typed_live = live.unwrap_or_else(|e| panic!("{cap}/{backend}: {e}"));
    for report in [
        &typed_dry,
        &typed_live,
        &completed(&wire_dry),
        &completed(&wire_live),
    ] {
        verify(report, c, action);
    }
    let count = session.doc.db.asset_count();
    assert_eq!(asset_count(&mut server), count as f64, "{cap}/{backend}");
    if let Some(uri) = &typed_live.output_uri {
        let record = session.doc.db.get_by_uri(uri).unwrap();
        assert!(!record.payload.is_empty());
        assert_eq!(
            asset_db::sha256_hex(&record.payload),
            typed_live.details["sha256"],
            "{backend}: {uri}"
        );
    } else {
        assert_eq!(count, 0, "{backend}");
    }
    eprintln!(
        "{cap}/{backend} {action} {} assets={count}",
        c.backend.maturity
    );
}

#[test]
fn every_published_provider_is_discovered_validated_and_observed() {
    let p = CapabilityPipeline::new();
    let spec = parse_json(include_str!(
        "../../../../docs/stage7/CAPABILITY_CONTRACT_SPEC.json"
    ))
    .unwrap();
    assert_eq!(
        parse_json(&p.export_contract_spec_json().unwrap()).unwrap(),
        spec
    );
    let mut server = AgentStdioServer::new(grant(), false);
    let discover = rpc(&mut server, TOOL_CAPABILITIES, json_obj(vec![]));
    assert_eq!(server.commands_used(), 0);
    let visible = field(field(&discover, "result"), "capabilities")
        .as_object()
        .unwrap();
    let registry = p.capabilities();
    assert_eq!(visible.len(), registry.capabilities.len());
    let mut checked = BTreeSet::new();
    let mut evaluated = BTreeSet::new();
    let mut unregistered = BTreeSet::new();
    for (cap, desc) in &registry.capabilities {
        let contracts = field(
            field(field(&spec, "capabilities"), cap),
            "provider_contracts",
        )
        .as_object()
        .unwrap();
        let row = &visible[cap];
        // The transport enforces capability scope even if one provider has narrower effects.
        assert_eq!(
            field(row, "scope").as_str(),
            Some(desc.permission.scope.as_str())
        );
        assert_eq!(
            field(row, "providers")
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_str().unwrap())
                .collect::<Vec<_>>(),
            contracts.keys().map(String::as_str).collect::<Vec<_>>()
        );
        for backend in &desc.backends {
            let id = backend.id.as_str();
            let Some(contract) = contracts.get(id) else {
                assert!(matches!(
                    p.provider_registry().select(cap, Some(id)),
                    Err(AgentError::UnsupportedCapability(_))
                ));
                for dry in [true, false] {
                    let req = args(cap, id, "solve_linear", dry, json_obj(vec![]));
                    refused(
                        &rpc(&mut server, TOOL_INVOKE, req),
                        INTERNAL_ERROR,
                        "unsupported_capability",
                    );
                }
                assert!(unregistered.insert((cap, id)));
                eprintln!("{cap}/{id} typed descriptor only, no capability.invoke provider");
                continue;
            };
            let c = p
                .provider_registry()
                .select(cap, Some(id))
                .unwrap()
                .contract();
            assert_eq!(&c.backend, backend);
            assert_eq!(
                to_json_canonical(&c.to_json_value()).unwrap(),
                to_json_canonical(contract).unwrap()
            );
            if c.backend.maturity == BackendMaturity::Evaluated {
                evaluated.insert(id);
            }
            assert!(checked.insert((cap, id)));
            let actions = field(contract, "actions").as_array().unwrap();
            assert!(!actions.is_empty());
            for action in actions {
                exercise(&p, c, action.as_str().unwrap(), desc.permission.scope);
            }
        }
    }
    assert_eq!(checked.len(), p.provider_registry().len());
    assert_eq!(
        checked.len() as i64,
        field(&spec, "provider_count").as_i64().unwrap()
    );
    assert_eq!(
        evaluated,
        BTreeSet::from(["nedo_fairing", "nedo_soft_body", "fem_nonlinear_nedo"])
    );
    assert!(!unregistered.is_empty());
    assert_eq!(server.commands_used(), 0);
}
