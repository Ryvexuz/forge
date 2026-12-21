//! Integration tests for `agent_model::workflow_catalog` (`forge.workflow-catalog.v1`).

use std::collections::{BTreeMap, BTreeSet};

use agent_api::workflow_manifest::StudioKind;
use agent_model::diff::{estimate_tokens, to_text};
use agent_model::mcp::tools_list;
use agent_model::workflow_catalog::{
    BridgeCapability, CatalogError, MAX_CATALOG_BYTES, RecipeStep, StudioDomain,
    ValidationIssueKind, ValidationSeverity, WORKFLOW_CATALOG_SCHEMA, WorkflowCatalog,
    WorkflowRecipe, builtin_studio_catalog,
};
use agent_model::workflow_mcp::{WorkflowPlanInspector, is_valid_studio_verb};

fn minimal_cap(id: &str, domain: StudioDomain, verb: &str) -> BridgeCapability {
    BridgeCapability {
        id: id.to_owned(),
        domain,
        verb: verb.to_owned(),
        summary: format!("Capability {id} summary."),
        wave: "iw8".to_owned(),
        inputs: vec!["in_a".to_owned()],
        outputs: vec!["out_a".to_owned()],
        params: vec!["name".to_owned()],
        tags: vec!["test".to_owned(), domain.as_str().to_owned()],
        deterministic: true,
        produces_artifacts: true,
    }
}

fn minimal_catalog() -> WorkflowCatalog {
    let mut catalog = WorkflowCatalog::new("test-catalog", "0.1.0");
    catalog
        .add_capability(minimal_cap("cad.a", StudioDomain::Cad, "cad_step_a"))
        .unwrap();
    catalog
        .add_capability(minimal_cap("dcc.b", StudioDomain::Dcc, "dcc_step_b"))
        .unwrap();
    catalog
        .add_capability(minimal_cap("sim.c", StudioDomain::SimAnalysis, "sim_step_c"))
        .unwrap();
    catalog
}

#[test]
fn studio_domain_matches_studio_kind_bijectively() {
    assert_eq!(StudioDomain::ALL.len(), StudioKind::ALL.len());
    for domain in StudioDomain::ALL {
        let kind = domain.to_studio_kind();
        assert_eq!(domain.as_str(), kind.as_str());
        assert_eq!(StudioDomain::from_studio_kind(kind), domain);
        assert_eq!(StudioDomain::from_name(domain.as_str()), Some(domain));
        assert_eq!(domain.to_string(), domain.as_str());
        assert_eq!(StudioDomain::from(kind), domain);
        assert_eq!(StudioKind::from(domain), kind);
    }
    assert_eq!(StudioDomain::from_name("unknown_domain"), None);
    assert_eq!(StudioDomain::from_name("CAD"), None);
}

#[test]
fn builtin_catalog_covers_all_domains_and_validates_cleanly() {
    let catalog = builtin_studio_catalog();
    assert_eq!(catalog.schema, WORKFLOW_CATALOG_SCHEMA);
    assert!(catalog.capabilities.len() >= 20);
    assert!(catalog.recipes.len() >= 4);

    let covered: BTreeSet<StudioDomain> = catalog.capabilities.iter().map(|c| c.domain).collect();
    let all: BTreeSet<StudioDomain> = StudioDomain::ALL.into_iter().collect();
    assert_eq!(covered, all, "built-in catalog must cover all 9 domains");

    let counts = catalog.domain_counts();
    let total_counts: usize = counts.values().sum();
    assert_eq!(total_counts, catalog.capabilities.len());
    for domain in StudioDomain::ALL {
        assert!(counts.get(domain.as_str()).copied().unwrap_or(0) >= 1);
    }

    for cap in &catalog.capabilities {
        assert!(
            is_valid_studio_verb(cap.domain.to_studio_kind(), &cap.verb),
            "verb '{}' invalid for domain '{}'",
            cap.verb,
            cap.domain
        );
    }

    let report = catalog.validate();
    assert!(
        report.valid,
        "built-in catalog failed validation: {:?}",
        report.issues
    );
    assert_eq!(report.error_count(), 0);
    assert_eq!(
        report.warning_count(),
        0,
        "unexpected warnings: {:?}",
        report.warnings()
    );
    assert_eq!(report.capability_count, catalog.capabilities.len());
    assert_eq!(report.recipe_count, catalog.recipes.len());
    assert_eq!(report.execution_orders.len(), catalog.recipes.len());
    assert_eq!(report.execution_waves.len(), catalog.recipes.len());
}

#[test]
fn builtin_catalog_queries_and_manifest_compilation() {
    let catalog = builtin_studio_catalog();

    assert_eq!(
        catalog.capability("cad.fem_study").map(|c| c.verb.as_str()),
        Some("cad_fem_study")
    );
    assert_eq!(
        catalog.capability_by_verb("eda_thermal").map(|c| c.id.as_str()),
        Some("eda.thermal")
    );
    assert!(catalog.capability("does.not.exist").is_none());

    let cad_caps = catalog.capabilities_in_domain(StudioDomain::Cad);
    assert_eq!(cad_caps.len(), 3);
    assert!(cad_caps.windows(2).all(|w| w[0].id < w[1].id));

    let thermal_caps = catalog.capabilities_with_tag("THERMAL");
    assert!(thermal_caps.iter().any(|c| c.id == "eda.thermal"));
    assert!(thermal_caps.iter().any(|c| c.id == "sim.field_study"));

    let inspector = WorkflowPlanInspector::default();
    for recipe in &catalog.recipes {
        let manifest = catalog
            .compile_recipe_manifest(&recipe.id)
            .unwrap_or_else(|e| panic!("recipe '{}' failed compile: {e}", recipe.id));
        inspector
            .validate_manifest(&manifest)
            .unwrap_or_else(|e| panic!("compiled manifest '{}' failed inspect: {e}", recipe.id));
        assert_eq!(manifest.steps.len(), recipe.steps.len());
    }

    assert!(matches!(
        catalog.compile_recipe_manifest("missing_recipe"),
        Err(CatalogError::UnknownRecipe(_))
    ));
}

#[test]
fn canonical_json_export_import_roundtrip_is_deterministic() {
    let catalog = builtin_studio_catalog();
    let exported_a = catalog.export_json().unwrap();
    let imported = WorkflowCatalog::import_json(&exported_a).unwrap();
    assert_eq!(imported, catalog);

    let exported_b = imported.export_json().unwrap();
    assert_eq!(exported_a, exported_b);
    assert_eq!(catalog.sha256_hex().unwrap(), imported.sha256_hex().unwrap());

    // Verify insertion-order independence across capabilities, recipes, steps, and list fields.
    let mut reordered = WorkflowCatalog::new(catalog.name.clone(), catalog.version.clone());
    for mut cap in catalog.capabilities.iter().cloned().rev() {
        cap.inputs.reverse();
        cap.outputs.reverse();
        cap.params.reverse();
        cap.tags.reverse();
        reordered.add_capability(cap).unwrap();
    }
    for mut recipe in catalog.recipes.iter().cloned().rev() {
        recipe.external_inputs.reverse();
        recipe.tags.reverse();
        recipe.steps.reverse();
        for step in &mut recipe.steps {
            step.depends_on.reverse();
        }
        reordered.add_recipe(recipe).unwrap();
    }
    assert_eq!(reordered.export_json().unwrap(), exported_a);
    assert_eq!(reordered.sha256_hex().unwrap(), catalog.sha256_hex().unwrap());
}

#[test]
fn parallel_waves_and_transitive_input_ancestry_succeed() {
    let catalog = minimal_catalog();
    let recipe = WorkflowRecipe {
        id: "diamond_transitive".to_owned(),
        name: "Diamond with Transitive Input".to_owned(),
        description: None,
        external_inputs: vec!["forge://in/seed".to_owned()],
        tags: vec!["test".to_owned()],
        steps: vec![
            RecipeStep {
                id: "s1".to_owned(),
                capability_id: "cad.a".to_owned(),
                args: vec!["run1".to_owned()],
                depends_on: Vec::new(),
                input_bindings: BTreeMap::from([("in_a".to_owned(), "forge://in/seed".to_owned())]),
                output_bindings: BTreeMap::from([(
                    "out_a".to_owned(),
                    "forge://out/s1".to_owned(),
                )]),
            },
            RecipeStep {
                id: "s2_left".to_owned(),
                capability_id: "dcc.b".to_owned(),
                args: vec!["run2".to_owned()],
                depends_on: vec!["s1".to_owned()],
                input_bindings: BTreeMap::from([("in_a".to_owned(), "forge://out/s1".to_owned())]),
                output_bindings: BTreeMap::from([(
                    "out_a".to_owned(),
                    "forge://out/s2l".to_owned(),
                )]),
            },
            RecipeStep {
                id: "s2_right".to_owned(),
                capability_id: "dcc.b".to_owned(),
                args: vec!["run3".to_owned()],
                depends_on: vec!["s1".to_owned()],
                input_bindings: BTreeMap::from([("in_a".to_owned(), "forge://out/s1".to_owned())]),
                output_bindings: BTreeMap::from([(
                    "out_a".to_owned(),
                    "forge://out/s2r".to_owned(),
                )]),
            },
            RecipeStep {
                id: "s3_join".to_owned(),
                capability_id: "sim.c".to_owned(),
                args: vec!["run4".to_owned()],
                depends_on: vec!["s2_left".to_owned(), "s2_right".to_owned()],
                // Consumes s1's output transitively through s2_left / s2_right.
                input_bindings: BTreeMap::from([("in_a".to_owned(), "forge://out/s1".to_owned())]),
                output_bindings: BTreeMap::from([(
                    "out_a".to_owned(),
                    "forge://out/final".to_owned(),
                )]),
            },
        ],
    };

    let report = catalog.validate_recipe(&recipe);
    assert!(report.valid, "unexpected issues: {:?}", report.issues);
    assert_eq!(
        report.execution_orders.get("diamond_transitive"),
        Some(&vec![
            "s1".to_owned(),
            "s2_left".to_owned(),
            "s2_right".to_owned(),
            "s3_join".to_owned()
        ])
    );
    assert_eq!(
        report.execution_waves.get("diamond_transitive"),
        Some(&vec![
            vec!["s1".to_owned()],
            vec!["s2_left".to_owned(), "s2_right".to_owned()],
            vec!["s3_join".to_owned()],
        ])
    );
}

#[test]
fn validation_catches_dependency_cycles_and_graph_errors() {
    let catalog = minimal_catalog();

    let cyclic = WorkflowRecipe {
        id: "cycle_3".to_owned(),
        name: "Cyclic Recipe".to_owned(),
        description: None,
        external_inputs: Vec::new(),
        tags: Vec::new(),
        steps: vec![
            RecipeStep {
                id: "a".to_owned(),
                capability_id: "cad.a".to_owned(),
                args: Vec::new(),
                depends_on: vec!["c".to_owned()],
                input_bindings: BTreeMap::new(),
                output_bindings: BTreeMap::new(),
            },
            RecipeStep {
                id: "b".to_owned(),
                capability_id: "dcc.b".to_owned(),
                args: Vec::new(),
                depends_on: vec!["a".to_owned()],
                input_bindings: BTreeMap::new(),
                output_bindings: BTreeMap::new(),
            },
            RecipeStep {
                id: "c".to_owned(),
                capability_id: "sim.c".to_owned(),
                args: Vec::new(),
                depends_on: vec!["b".to_owned()],
                input_bindings: BTreeMap::new(),
                output_bindings: BTreeMap::new(),
            },
        ],
    };
    let report = catalog.validate_recipe(&cyclic);
    assert!(!report.valid);
    assert!(report.has_issue(ValidationIssueKind::DependencyCycle));
    assert!(report.execution_orders.is_empty());

    let bad_deps = WorkflowRecipe {
        id: "bad_deps".to_owned(),
        name: "Bad Dependencies".to_owned(),
        description: None,
        external_inputs: Vec::new(),
        tags: Vec::new(),
        steps: vec![RecipeStep {
            id: "only".to_owned(),
            capability_id: "unknown.cap".to_owned(),
            args: vec!["#comment".to_owned(), "bad arg".to_owned()],
            depends_on: vec![
                "only".to_owned(),
                "ghost".to_owned(),
                "ghost".to_owned(),
            ],
            input_bindings: BTreeMap::new(),
            output_bindings: BTreeMap::new(),
        }],
    };
    let report = catalog.validate_recipe(&bad_deps);
    assert!(!report.valid);
    assert!(report.has_issue(ValidationIssueKind::UnknownCapability));
    assert!(report.has_issue(ValidationIssueKind::InvalidArgument));
    assert!(report.has_issue(ValidationIssueKind::SelfDependency));
    assert!(report.has_issue(ValidationIssueKind::MissingDependency));
    assert!(report.has_issue(ValidationIssueKind::DuplicateDependency));

    let empty = WorkflowRecipe {
        id: "empty".to_owned(),
        name: "Empty".to_owned(),
        description: None,
        external_inputs: Vec::new(),
        tags: Vec::new(),
        steps: Vec::new(),
    };
    let report = catalog.validate_recipe(&empty);
    assert!(!report.valid);
    assert!(report.has_issue(ValidationIssueKind::EmptyRecipe));
}

#[test]
fn validation_catches_io_slot_uri_and_causality_errors() {
    let mut catalog = minimal_catalog();
    catalog
        .add_capability(BridgeCapability {
            id: "cad.nondet".to_owned(),
            domain: StudioDomain::Cad,
            verb: "cad_nondet".to_owned(),
            summary: "Non-deterministic test capability.".to_owned(),
            wave: "iw8".to_owned(),
            inputs: vec!["in_a".to_owned()],
            outputs: vec!["out_a".to_owned()],
            params: Vec::new(),
            tags: Vec::new(),
            deterministic: false,
            produces_artifacts: true,
        })
        .unwrap();

    let recipe = WorkflowRecipe {
        id: "io_errors".to_owned(),
        name: "IO Errors".to_owned(),
        description: None,
        external_inputs: vec!["forge://unused".to_owned()],
        tags: Vec::new(),
        steps: vec![
            RecipeStep {
                id: "producer".to_owned(),
                capability_id: "cad.nondet".to_owned(),
                args: Vec::new(),
                depends_on: Vec::new(),
                input_bindings: BTreeMap::from([
                    ("bad_in".to_owned(), "forge://missing".to_owned()),
                    ("in_a".to_owned(), "forge://dup".to_owned()),
                ]),
                output_bindings: BTreeMap::from([
                    ("out_a".to_owned(), "forge://dup".to_owned()),
                    ("bad_out".to_owned(), "forge://escape/../x".to_owned()),
                ]),
            },
            RecipeStep {
                id: "consumer_no_dep".to_owned(),
                capability_id: "dcc.b".to_owned(),
                args: Vec::new(),
                // Intentionally omits depends_on: ["producer"].
                depends_on: Vec::new(),
                input_bindings: BTreeMap::from([("in_a".to_owned(), "forge://dup".to_owned())]),
                output_bindings: BTreeMap::from([("out_a".to_owned(), "forge://dup".to_owned())]),
            },
        ],
    };

    let report = catalog.validate_recipe(&recipe);
    assert!(!report.valid);
    assert!(report.has_issue(ValidationIssueKind::UnknownInputSlot));
    assert!(report.has_issue(ValidationIssueKind::UnsatisfiedInput));
    assert!(report.has_issue(ValidationIssueKind::SelfInputDependency));
    assert!(report.has_issue(ValidationIssueKind::UnknownOutputSlot));
    assert!(report.has_issue(ValidationIssueKind::InvalidBindingUri));
    assert!(report.has_issue(ValidationIssueKind::DuplicateOutputUri));
    assert!(report.has_issue(ValidationIssueKind::MissingInputDependency));
    assert!(report.has_issue(ValidationIssueKind::UnusedExternalInput));
    assert!(report.has_issue(ValidationIssueKind::NonDeterministicCapability));

    assert!(
        report
            .warnings()
            .iter()
            .all(|w| w.severity == ValidationSeverity::Warning)
    );
    let rendered = report.render_json();
    assert!(rendered.contains("\"valid\":false"));
    assert!(rendered.contains("\"duplicate_output_uri\""));
}

#[test]
fn add_and_validate_reject_duplicate_capabilities_and_verbs() {
    let mut catalog = minimal_catalog();

    assert!(matches!(
        catalog.add_capability(minimal_cap("cad.a", StudioDomain::Cad, "cad_other")),
        Err(CatalogError::DuplicateCapability(_))
    ));
    assert!(matches!(
        catalog.add_capability(minimal_cap("cad.other", StudioDomain::Cad, "cad_step_a")),
        Err(CatalogError::DuplicateVerb { .. })
    ));
    assert!(matches!(
        catalog.add_capability(minimal_cap(
            "cad.bad_verb",
            StudioDomain::Cad,
            "workflow_run"
        )),
        Err(CatalogError::InvalidVerb { .. })
    ));
    assert!(matches!(
        catalog.add_capability(minimal_cap("cad.wrong_ns", StudioDomain::Cad, "audio_mix")),
        Err(CatalogError::InvalidVerb { .. })
    ));

    // Direct struct mutation caught by validate().
    catalog
        .capabilities
        .push(minimal_cap("cad.a", StudioDomain::Cad, "cad_step_a"));
    let report = catalog.validate();
    assert!(!report.valid);
    assert!(report.has_issue(ValidationIssueKind::DuplicateCapability));
    assert!(report.has_issue(ValidationIssueKind::DuplicateVerb));
}

#[test]
fn strict_json_import_rejects_malformed_and_policy_violating_inputs() {
    let err = WorkflowCatalog::import_json(
        r#"{"schema":"wrong.v1","name":"x","version":"1","capabilities":[],"recipes":[]}"#,
    )
    .unwrap_err();
    assert_eq!(err.code(), "wrong_schema");

    let err = WorkflowCatalog::import_json(
        r#"{"schema":"forge.workflow-catalog.v1","name":"x","version":"1","extra":true,"capabilities":[],"recipes":[]}"#,
    )
    .unwrap_err();
    assert_eq!(err.code(), "unknown_field");

    let err = WorkflowCatalog::import_json(
        r#"{"schema":"forge.workflow-catalog.v1","name":"a","name":"b","version":"1","capabilities":[],"recipes":[]}"#,
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_json");

    let err = WorkflowCatalog::import_json(
        r#"{"schema":"forge.workflow-catalog.v1","name":"x","version":"1","capabilities":[{"id":"c1","domain":"bogus","verb":"cad_x","summary":"s","wave":"w","deterministic":true,"produces_artifacts":true}],"recipes":[]}"#,
    )
    .unwrap_err();
    assert_eq!(err.code(), "unknown_domain");

    let err = WorkflowCatalog::import_json(
        r#"{"schema":"forge.workflow-catalog.v1","name":"x","version":"1","capabilities":[{"id":"c1","domain":"cad","verb":"workflow_run","summary":"s","wave":"w","deterministic":true,"produces_artifacts":true}],"recipes":[]}"#,
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_verb");

    let oversized = " ".repeat(MAX_CATALOG_BYTES + 1);
    let err = WorkflowCatalog::import_json(&oversized).unwrap_err();
    assert_eq!(err.code(), "payload_too_large");
    assert_eq!(
        err.to_json_value().as_object().unwrap().get("ok"),
        Some(&agent_api::json::JsonValue::Bool(false))
    );
}

#[test]
fn mcp_tools_list_remains_unchanged_and_within_900_tokens() {
    let list = tools_list();
    let names: Vec<&str> = list
        .as_object()
        .and_then(|o| o.get("tools"))
        .and_then(|t| t.as_array())
        .unwrap()
        .iter()
        .filter_map(|t| t.as_object()?.get("name")?.as_str())
        .collect();
    assert_eq!(names, vec!["eval", "inspect", "tx", "export", "asset_gen"]);

    let tokens = estimate_tokens(&to_text(&list));
    assert!(
        tokens <= 900,
        "tools/list token budget exceeded: {tokens} > 900"
    );
}
