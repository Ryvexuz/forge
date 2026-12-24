//! Descriptor checks for the built-in recipes. Studio's recipe_dataflow tests
//! independently inspect what each executing bridge produced and depended on.

use agent_api::workflow_manifest::WorkflowManifest;
use agent_model::{
    workflow_catalog::{CatalogError, ValidationIssueKind, builtin_studio_catalog},
    workflow_mcp::WorkflowPlanInspector,
};
use std::collections::BTreeSet;

#[test]
fn builtins_compile_each_declared_step_and_output_in_dependency_order() {
    let catalog = builtin_studio_catalog();
    let inspector = WorkflowPlanInspector::default();
    let report = catalog.validate();
    assert!(report.valid, "{:?}", report.issues);
    for id in [
        "cad_to_fem_and_bom",
        "pcb_thermal_verification",
        "terrain_to_delivery",
        "game_asset_lineage",
    ] {
        assert!(catalog.recipe(id).is_some(), "{id}");
    }

    for recipe in &catalog.recipes {
        let manifest = catalog.compile_recipe_manifest(&recipe.id).unwrap();
        inspector.validate_manifest(&manifest).unwrap();
        let wire = WorkflowManifest::from_json_str(&manifest.to_json()).unwrap();
        assert_eq!(wire, manifest);
        let order = wire.execution_order().unwrap();
        assert_eq!(order.len(), recipe.steps.len());
        let mut available: BTreeSet<_> = recipe.external_inputs.iter().collect();
        let mut executed = BTreeSet::new();
        for step in order {
            let declared = recipe.steps.iter().find(|s| s.id == step.id).unwrap();
            let cap = catalog.capability(&declared.capability_id).unwrap();
            assert_eq!(step.verb, cap.verb);
            assert_eq!(step.studio, cap.domain.to_studio_kind());
            assert_eq!(step.args, declared.args);
            let mut expected = declared.depends_on.clone();
            expected.sort();
            assert_eq!(step.depends_on, expected);
            assert!(step.depends_on.iter().all(|id| executed.contains(id)));
            assert!(executed.insert(&step.id));
            for (slot, input) in &declared.input_bindings {
                assert!(cap.inputs.contains(slot), "{}.{slot}", step.id);
                assert!(available.contains(input), "{} needs {input}", step.id);
            }
            let mut outputs: Vec<_> = declared.output_bindings.values().cloned().collect();
            outputs.sort();
            assert_eq!(step.produces, outputs, "{}.{}", recipe.id, step.id);
            for (slot, uri) in &declared.output_bindings {
                assert!(cap.outputs.contains(slot), "{}.{slot}", step.id);
                assert!(available.insert(uri), "duplicate output {uri}");
            }
        }
    }
}

#[test]
fn descriptor_validation_and_executable_input_routing_are_distinct_observations() {
    let catalog = builtin_studio_catalog();
    for (recipe_index, recipe) in catalog.recipes.iter().enumerate() {
        let baseline = catalog.compile_recipe_manifest(&recipe.id).unwrap();
        let script = baseline.compile_script().unwrap();
        for (step_index, step) in recipe.steps.iter().enumerate() {
            for (slot, source) in &step.input_bindings {
                // Removing the declared provider of an input must fail at
                // descriptor validation, before a script can be compiled.
                let mut edited = catalog.clone();
                let changed = &mut edited.recipes[recipe_index];
                let replacement = format!("forge://inputs/alternate_{}_{slot}", step.id);
                *changed.steps[step_index]
                    .input_bindings
                    .get_mut(slot)
                    .unwrap() = replacement.clone();
                let invalid = edited.validate_recipe(&edited.recipes[recipe_index]);
                assert!(
                    !invalid.valid && invalid.has_issue(ValidationIssueKind::UnsatisfiedInput),
                    "{}.{}.{slot}: {:?}",
                    recipe.id,
                    step.id,
                    invalid.issues
                );
                assert!(matches!(
                    edited.compile_recipe_manifest(&recipe.id),
                    Err(CatalogError::InvalidRecipe { .. })
                ));

                // Authorize that alternative in the descriptor only. Leave all
                // scalar arguments and ordering edges alone. A future executor
                // may legitimately carry this change, so report what survived.
                edited.recipes[recipe_index]
                    .external_inputs
                    .push(replacement.clone());
                let rebound = edited.compile_recipe_manifest(&recipe.id).unwrap();
                WorkflowPlanInspector::default()
                    .validate_manifest(&rebound)
                    .unwrap();
                assert_ne!(catalog.sha256_hex().unwrap(), edited.sha256_hex().unwrap());
                let (wire, commands) = (rebound.to_json(), rebound.compile_script().unwrap());
                let routing = if rebound == baseline && commands == script {
                    "no change to manifest or commands"
                } else if wire.contains(&replacement) || commands.contains(&replacement) {
                    "alternate URI present in executable plan"
                } else {
                    "plan changed without an explicit alternate URI"
                };
                eprintln!(
                    "descriptor {}.{}.{slot} {source} -> {replacement}: {routing}",
                    recipe.id, step.id
                );
            }
        }
    }
}
