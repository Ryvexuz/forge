//! Modular Layer-3 [`CapabilityProvider`] implementations and domain engine bridges.

pub mod asset_db;
pub mod code_intel;
pub mod geometry;
pub mod nodegraph;
pub mod numerics;
pub mod physics;
pub mod rendering;
pub mod simulation;
pub mod studio_pipelines;
pub mod studio_workflows;

use agent_api::{
    CapabilityContract, CapabilityRegistry, ContractParameter, OutputShapeSpec, ProviderRegistry,
    canonical_error_codes,
};

pub(crate) fn contract_from_registry(
    cap_id: &str,
    backend_id: &str,
    actions: &[&str],
    parameters: Vec<ContractParameter>,
    output_shape: OutputShapeSpec,
    security_policies: &[&str],
) -> CapabilityContract {
    let reg = CapabilityRegistry::v1_default();
    let desc = reg
        .get(cap_id)
        .unwrap_or_else(|| panic!("missing capability descriptor '{cap_id}' in v1_default"));
    let backend = desc
        .backends
        .iter()
        .find(|b| b.id == backend_id)
        .unwrap_or_else(|| panic!("missing backend '{backend_id}' under '{cap_id}'"))
        .clone();

    CapabilityContract {
        capability_id: cap_id.to_string(),
        backend_id: backend_id.to_string(),
        domain: desc.domain,
        backend,
        actions: actions.iter().map(|s| (*s).to_string()).collect(),
        parameters,
        output_shape,
        error_codes: canonical_error_codes()
            .into_iter()
            .map(str::to_string)
            .collect(),
        resource_budget: desc.resource_budget.clone(),
        permission: desc.permission.clone(),
        security_policies: security_policies.iter().map(|s| (*s).to_string()).collect(),
    }
}

/// Builds the canonical `BTreeMap`-ordered Layer-3 [`ProviderRegistry`].
pub fn build_default_provider_registry() -> ProviderRegistry {
    let mut reg = ProviderRegistry::new();
    numerics::register(&mut reg);
    asset_db::register(&mut reg);
    geometry::register(&mut reg);
    rendering::register(&mut reg);
    code_intel::register(&mut reg);
    nodegraph::register(&mut reg);
    physics::register(&mut reg);
    simulation::register(&mut reg);
    studio_pipelines::register(&mut reg);
    reg
}
