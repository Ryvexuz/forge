//! The portable protocol knows which backends exist. Only a host can execute them.
use agent_api::{
    AgentError, AgentOperation, AgentRequest, AgentSession, CapabilityPolicy, CapabilityRegistry,
    PolicyBudget, parse_json,
};
use std::collections::BTreeMap;

fn call(capability: &str, backend: &str, action: &str, dry_run: bool) -> AgentRequest {
    let mut request = AgentRequest::new(
        "policy",
        AgentOperation::InvokeBackend {
            capability_id: capability.into(),
            backend_id: Some(backend.into()),
            action: action.into(),
            params: BTreeMap::new(),
        },
    );
    request.dry_run = dry_run;
    request
}

#[test]
fn registered_backend_preflight_never_promises_a_host_or_overrides_a_denial() {
    let registry = CapabilityRegistry::v1_default();
    let mut plain = AgentSession::new(PolicyBudget::default());
    let mut restricted = AgentSession::new(PolicyBudget::default());
    let mut checked = 0;
    for (name, descriptor) in &registry.capabilities {
        restricted.set_capability_policy(CapabilityPolicy {
            denied_capabilities: vec![name.clone()],
            ..CapabilityPolicy::default()
        });
        for backend in &descriptor.backends {
            for dry in [false, true] {
                let req = call(name, &backend.id, "host_action", dry);
                plain.preflight_request(&req).unwrap();
                let denied = restricted.preflight_request(&req).unwrap_err();
                assert!(
                    matches!(denied, AgentError::PolicyDenied(_)),
                    "{name}: {denied}"
                );
                let json = req.to_json().unwrap();
                for (session, expected) in [
                    (&mut plain, "unsupported_capability"),
                    (&mut restricted, "policy_denied"),
                ] {
                    let response = parse_json(&session.execute_json(&json)).unwrap();
                    let error = response.get("error").unwrap();
                    assert_eq!(
                        error.get("code").unwrap().as_str(),
                        Some(expected),
                        "{name}/{} dry={dry} {response:?}",
                        backend.id
                    );
                    assert_eq!(session.entity_count(), 0);
                    assert_eq!(session.doc.db.asset_count(), 0);
                    assert!(session.command_log().is_empty());
                }
                let unregistered = call(name, "no_such_provider", "host_action", dry);
                assert!(matches!(
                    plain.preflight_request(&unregistered),
                    Err(AgentError::UnsupportedCapability(_))
                ));
                let blank = call(name, &backend.id, " ", dry);
                assert!(matches!(
                    plain.preflight_request(&blank),
                    Err(AgentError::ValidationFailed(_))
                ));
                checked += 1;
            }
        }
    }
    assert!(checked > 0);
    assert_eq!(
        checked,
        2 * registry
            .capabilities
            .values()
            .map(|d| d.backends.len())
            .sum::<usize>()
    );
}
