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

#[test]
fn builtin_compiled_manifests_match_bridge_published_uris() {
    let catalog = builtin_studio_catalog();

    // Expected exact AssetDb URIs published by each bridge in `host/desktop-studio/src/`
    // when invoked with each step's `args[0]` name.
    let expected_produces = |verb: &str, name: &str| -> Vec<String> {
        match verb {
            "cad_sketch_cam" => vec![
                format!("cad://sketch_cam/{name}/gcode"),
                format!("cad://sketch_cam/{name}/manifest.json"),
                format!("cad://sketch_cam/{name}/step"),
            ],
            "cad_assembly_bom" => vec![
                format!("cad://assembly_bom/{name}/bom.csv"),
                format!("cad://assembly_bom/{name}/drawing.dxf"),
                format!("cad://assembly_bom/{name}/report.json"),
            ],
            "cad_fem_study" => vec![
                format!("cad://fem_bridge/{name}/{name}.cad_part.txt"),
                format!("cad://fem_bridge/{name}/{name}.nodal_results.csv"),
                format!("cad://fem_bridge/{name}/{name}.structural_report.json"),
                format!("cad://fem_bridge/{name}/{name}.von_mises_heatmap.png"),
            ],
            "sim_matrix_sweep" => vec![
                format!("sim://matrix_sweep/{name}/plot.png"),
                format!("sim://matrix_sweep/{name}/plot.svg"),
                format!("sim://matrix_sweep/{name}/report.json"),
                format!("sim://matrix_sweep/{name}/sweep.csv"),
            ],
            "eda_thermal" => vec![
                format!("eda://thermal_bridge/{name}/drc_report.json"),
                format!("eda://thermal_bridge/{name}/manifest.json"),
                format!("eda://thermal_bridge/{name}/thermal_heatmap.png"),
                format!("eda://thermal_bridge/{name}/thermal_hotspots.csv"),
                format!("eda://thermal_bridge/{name}/thermal_hotspots.json"),
            ],
            "sim_field_study" => vec![
                format!("sim://field_study/{name}/heatmap.png"),
                format!("sim://field_study/{name}/probes.csv"),
                format!("sim://field_study/{name}/report.json"),
            ],
            "geo_terrain" => vec![
                format!("geo://terrain/{name}/dem.asc"),
                format!("geo://terrain/{name}/metadata.json"),
                format!("geo://terrain/{name}/profile.csv"),
                format!("geo://terrain/{name}/relief.png"),
                format!("geo://terrain/{name}/terrain.obj"),
            ],
            "dcc_lod_chain" => vec![
                format!("dcc://lod_bridge/{name}/lod0.obj"),
                format!("dcc://lod_bridge/{name}/lod_manifest.json"),
                format!("dcc://lod_bridge/{name}/lod_metrics.csv"),
                format!("dcc://lod_bridge/{name}/lod_preview.png"),
            ],
            "texture_pbr_bake" => vec![format!("texture://lookdev_pbr/{name}/material_set.json")],
            "lookdev_turntable" => vec![
                format!("render://lookdev/{name}/contact_sheet.png"),
                format!("render://lookdev/{name}/manifest.json"),
            ],
            "image_color_sheet" => vec![
                format!("color_sheet://proof/{name}/compliance_report.json"),
                format!("color_sheet://proof/{name}/proof_sheet.png"),
            ],
            "media_mograph" => vec![format!("media://mograph/{name}/manifest.json")],
            "audio_game_cues" => vec![
                format!("audio://game_bridge/{name}/cue_sheet.json"),
                format!("audio://game_bridge/{name}/master.wav"),
            ],
            "audio_spectral" => vec![
                format!("audio://spectral_bridge/{name}/diagnostics.json"),
                format!("audio://spectral_bridge/{name}/mastered.wav"),
                format!("audio://spectral_bridge/{name}/spectral_bands.csv"),
                format!("audio://spectral_bridge/{name}/spectrogram.png"),
            ],
            "media_nle_delivery" => vec![
                format!("media://nle_delivery/{name}/{name}.edl"),
                format!("media://nle_delivery/{name}/{name}_delivery.json"),
                format!("media://nle_delivery/{name}/{name}_mix.wav"),
                format!("media://nle_delivery/{name}/{name}_poster.png"),
            ],
            "dcc_character_bundle" => vec![
                format!("dcc://character/{name}/clip.json"),
                format!("dcc://character/{name}/rig.json"),
            ],
            "dcc_game_bundle" => vec![format!("game://bundles/{name}/bundle_manifest.json")],
            // `dev_asset_lineage` writes files to disk only and publishes no AssetDb URI.
            "dev_asset_lineage" => Vec::new(),
            other => panic!("unexpected verb '{other}' in built-in recipe"),
        }
    };

    let mut checked_non_empty = 0usize;
    let mut checked_lineage = false;
    for recipe in &catalog.recipes {
        for step in &recipe.steps {
            for uri in step
                .input_bindings
                .values()
                .chain(step.output_bindings.values())
            {
                assert!(
                    !uri.starts_with("forge://artifacts/"),
                    "recipe '{}' step '{}' still uses invented URI '{uri}'",
                    recipe.id,
                    step.id
                );
            }
        }
        let manifest = catalog.compile_recipe_manifest(&recipe.id).unwrap();
        for step in &manifest.steps {
            let name = step.args.first().map(String::as_str).unwrap_or("");
            let allowed = expected_produces(&step.verb, name);
            if step.verb == "dev_asset_lineage" {
                assert!(
                    step.produces.is_empty(),
                    "dev_asset_lineage publishes no AssetDb URI, got {:?}",
                    step.produces
                );
                checked_lineage = true;
            } else {
                assert!(
                    !step.produces.is_empty(),
                    "recipe '{}' step '{}' ({}) should publish real AssetDb URIs",
                    recipe.id,
                    step.id,
                    step.verb
                );
                checked_non_empty += 1;
            }
            for uri in &step.produces {
                assert!(
                    !uri.starts_with("forge://artifacts/"),
                    "compiled manifest '{}' step '{}' contains invented URI '{uri}'",
                    recipe.id,
                    step.id
                );
                assert!(
                    allowed.contains(uri),
                    "recipe '{}' step '{}' ({}) declares '{uri}' which is not published by the bridge (expected one of {allowed:?})",
                    recipe.id,
                    step.id,
                    step.verb
                );
            }
        }
    }
    assert!(checked_non_empty >= 20);
    assert!(checked_lineage);
}

#[test]
fn builtin_recipe_step_args_satisfy_bridge_limits() {
    let catalog = builtin_studio_catalog();
    let parse_f64 = |raw: &str, ctx: &str| -> f64 {
        let v = raw
            .parse::<f64>()
            .unwrap_or_else(|e| panic!("{ctx}: invalid float '{raw}': {e}"));
        assert!(v.is_finite(), "{ctx}: value must be finite (got {raw})");
        v
    };
    let parse_usize = |raw: &str, ctx: &str| -> usize {
        raw.parse::<usize>()
            .unwrap_or_else(|e| panic!("{ctx}: invalid usize '{raw}': {e}"))
    };
    let parse_u32 = |raw: &str, ctx: &str| -> u32 {
        raw.parse::<u32>()
            .unwrap_or_else(|e| panic!("{ctx}: invalid u32 '{raw}': {e}"))
    };

    let mut checked_lod_steps = 0usize;
    let mut checked_steps = 0usize;

    for recipe in &catalog.recipes {
        let manifest = catalog.compile_recipe_manifest(&recipe.id).unwrap();
        for step in &manifest.steps {
            let ctx = format!("recipe '{}' step '{}' ({})", recipe.id, step.id, step.verb);
            let args = &step.args;
            assert!(!args.is_empty(), "{ctx}: missing asset name arg[0]");
            let name = &args[0];
            let max_name_len = if step.verb == "media_nle_delivery" {
                48
            } else {
                64
            };
            assert!(
                !name.is_empty()
                    && name.len() <= max_name_len
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                "{ctx}: invalid bridge name '{name}'"
            );

            // Bounds mirror the validators in `host/desktop-studio/src/*_bridge.rs`.
            match step.verb.as_str() {
                "cad_sketch_cam" => {
                    assert_eq!(args.len(), 4, "{ctx}: expected <name> <w> <h> <t>");
                    let w = parse_f64(&args[1], &ctx);
                    let h = parse_f64(&args[2], &ctx);
                    let t = parse_f64(&args[3], &ctx);
                    assert!(w > 0.0 && w <= 2_000.0, "{ctx}: width_mm={w}");
                    assert!(h > 0.0 && h <= 2_000.0, "{ctx}: height_mm={h}");
                    assert!(t > 0.0 && t <= 200.0, "{ctx}: thickness_mm={t}");
                }
                "cad_assembly_bom" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [shaft_length_mm]"
                    );
                    if let Some(raw) = args.get(1) {
                        let len = parse_f64(raw, &ctx);
                        assert!(len > 0.0 && len <= 5_000.0, "{ctx}: shaft_length_mm={len}");
                    }
                }
                "cad_fem_study" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [tip_force_n]"
                    );
                    if let Some(raw) = args.get(1) {
                        let force = parse_f64(raw, &ctx);
                        assert!(force.abs() <= 1.0e9, "{ctx}: tip_force_n={force}");
                    }
                }
                "sim_matrix_sweep" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [steps]"
                    );
                    if let Some(raw) = args.get(1) {
                        let steps = parse_usize(raw, &ctx);
                        assert!((2..=512).contains(&steps), "{ctx}: steps={steps}");
                    }
                }
                "eda_thermal" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [u1_power_w]"
                    );
                    if let Some(raw) = args.get(1) {
                        let power = parse_f64(raw, &ctx);
                        assert!(
                            (0.0..=1_000.0).contains(&power),
                            "{ctx}: u1_power_w={power}"
                        );
                    }
                }
                "sim_field_study" => {
                    assert_eq!(args.len(), 2, "{ctx}: expected <name> <cfd|thermal>");
                    assert!(
                        matches!(args[1].as_str(), "cfd" | "thermal"),
                        "{ctx}: unsupported field study kind '{}'",
                        args[1]
                    );
                }
                "geo_terrain" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [cells]"
                    );
                    if let Some(raw) = args.get(1) {
                        let cells = parse_usize(raw, &ctx);
                        assert!((2..=256).contains(&cells), "{ctx}: cells={cells}");
                    }
                }
                "dcc_lod_chain" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [subdivision_level]"
                    );
                    let level = args.get(1).map_or(3, |raw| parse_u32(raw, &ctx));
                    assert!(
                        (3..=5).contains(&level),
                        "{ctx}: subdivision_level={level} outside valid default range 3..=5"
                    );
                    // Cross-check default DccLodBridgeSpec triangle budget and LOD target floor.
                    let lod0 = 12usize * 4usize.pow(level);
                    assert!(
                        lod0 <= 20_000,
                        "{ctx}: lod0={lod0} exceeds max_triangles 20000"
                    );
                    for (i, ratio) in [0.5_f64, 0.25, 0.125].iter().enumerate() {
                        let target = (ratio * lod0 as f64).floor() as usize;
                        assert!(
                            target >= 32,
                            "{ctx}: LOD{} target {target} (level {level}) below min_triangles 32",
                            i + 1
                        );
                    }
                    checked_lod_steps += 1;
                }
                "texture_pbr_bake" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [size]"
                    );
                    if let Some(raw) = args.get(1) {
                        let size = parse_usize(raw, &ctx);
                        assert!((4..=2_048).contains(&size), "{ctx}: size={size}");
                    }
                }
                "lookdev_turntable" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [angles]"
                    );
                    if let Some(raw) = args.get(1) {
                        let angles = parse_usize(raw, &ctx);
                        assert!((2..=16).contains(&angles), "{ctx}: angles={angles}");
                    }
                }
                "image_color_sheet" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [exposure_stops]"
                    );
                    if let Some(raw) = args.get(1) {
                        let stops = parse_f64(raw, &ctx);
                        assert!(
                            (-8.0..=8.0).contains(&stops),
                            "{ctx}: exposure_stops={stops}"
                        );
                    }
                }
                "media_mograph" => {
                    assert!(
                        args.len() >= 2 && !args[1].is_empty(),
                        "{ctx}: missing title"
                    );
                }
                "audio_game_cues" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [target_lufs]"
                    );
                    if let Some(raw) = args.get(1) {
                        let lufs = parse_f64(raw, &ctx);
                        assert!((-36.0..=-6.0).contains(&lufs), "{ctx}: target_lufs={lufs}");
                    }
                }
                "audio_spectral" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [pre_gain_db]"
                    );
                    if let Some(raw) = args.get(1) {
                        let gain = parse_f64(raw, &ctx);
                        assert!((-60.0..=24.0).contains(&gain), "{ctx}: pre_gain_db={gain}");
                    }
                }
                "media_nle_delivery" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [target_lufs]"
                    );
                    if let Some(raw) = args.get(1) {
                        let lufs = parse_f64(raw, &ctx);
                        assert!((-31.0..=-10.0).contains(&lufs), "{ctx}: target_lufs={lufs}");
                    }
                }
                "dcc_character_bundle" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [frames]"
                    );
                    if let Some(raw) = args.get(1) {
                        let frames = parse_usize(raw, &ctx);
                        assert!((2..=600).contains(&frames), "{ctx}: frames={frames}");
                    }
                }
                "dcc_game_bundle" => {
                    assert!(
                        (1..=2).contains(&args.len()),
                        "{ctx}: expected <name> [ticks]"
                    );
                    if let Some(raw) = args.get(1) {
                        let ticks = parse_usize(raw, &ctx);
                        assert!((1..=600).contains(&ticks), "{ctx}: ticks={ticks}");
                    }
                }
                "dev_asset_lineage" => {
                    assert_eq!(args.len(), 1, "{ctx}: expected <name>");
                }
                other => panic!("unexpected verb '{other}' in built-in recipe"),
            }
            checked_steps += 1;
        }
    }

    assert_eq!(
        checked_lod_steps, 2,
        "expected two dcc_lod_chain built-in steps"
    );
    assert!(checked_steps >= 20);
}

#[test]
fn validation_rejects_missing_declared_input_bindings() {
    let builtin = builtin_studio_catalog();
    let missing_fem_input = WorkflowRecipe {
        id: "fem_missing_input".to_owned(),
        name: "FEM Study Missing Assembly Model".to_owned(),
        description: None,
        external_inputs: Vec::new(),
        tags: Vec::new(),
        steps: vec![RecipeStep {
            id: "fem_study".to_owned(),
            capability_id: "cad.fem_study".to_owned(),
            args: vec!["bracket_fem".to_owned(), "250".to_owned()],
            depends_on: Vec::new(),
            input_bindings: BTreeMap::new(),
            output_bindings: BTreeMap::from([(
                "fem_report".to_owned(),
                "cad://fem_bridge/bracket_fem/bracket_fem.structural_report.json".to_owned(),
            )]),
        }],
    };
    let report = builtin.validate_recipe(&missing_fem_input);
    assert!(
        !report.valid,
        "missing declared input must fail validation: {:?}",
        report.issues
    );
    assert!(report.has_issue(ValidationIssueKind::MissingInputBinding));
    assert!(report.errors().iter().any(|i| {
        i.kind == ValidationIssueKind::MissingInputBinding
            && i.step_id.as_deref() == Some("fem_study")
            && i.subject.as_deref() == Some("assembly_model")
    }));
    assert!(matches!(
        builtin.compile_recipe_manifest("fem_missing_input"),
        Err(CatalogError::UnknownRecipe(_))
    ));

    // Partial binding on a multi-input capability must still report the missing slot.
    let partial = WorkflowRecipe {
        id: "eda_partial_input".to_owned(),
        name: "EDA Thermal Missing Assembly Model".to_owned(),
        description: None,
        external_inputs: vec!["forge://inputs/controller_pcb.json".to_owned()],
        tags: Vec::new(),
        steps: vec![RecipeStep {
            id: "pcb_thermal".to_owned(),
            capability_id: "eda.thermal".to_owned(),
            args: vec!["ctrl_board".to_owned(), "3.5".to_owned()],
            depends_on: Vec::new(),
            input_bindings: BTreeMap::from([(
                "pcb_spec".to_owned(),
                "forge://inputs/controller_pcb.json".to_owned(),
            )]),
            output_bindings: BTreeMap::from([(
                "thermal_layout".to_owned(),
                "eda://thermal_bridge/ctrl_board/manifest.json".to_owned(),
            )]),
        }],
    };
    let partial_report = builtin.validate_recipe(&partial);
    assert!(!partial_report.valid);
    assert!(partial_report.errors().iter().any(|i| {
        i.kind == ValidationIssueKind::MissingInputBinding
            && i.step_id.as_deref() == Some("pcb_thermal")
            && i.subject.as_deref() == Some("assembly_model")
    }));

    // Supplying the missing slot resolves the error.
    let mut complete = partial;
    complete
        .external_inputs
        .push("forge://inputs/assy.dxf".to_owned());
    complete.steps[0].input_bindings.insert(
        "assembly_model".to_owned(),
        "forge://inputs/assy.dxf".to_owned(),
    );
    let ok_report = builtin.validate_recipe(&complete);
    assert!(ok_report.valid, "unexpected issues: {:?}", ok_report.issues);
}

#[test]
fn validation_rejects_external_and_produced_uri_overlap() {
    let catalog = minimal_catalog();

    // Variant 1: self-input bypass via external_inputs.
    let self_bypass = WorkflowRecipe {
        id: "ext_self_input".to_owned(),
        name: "External Self Input Bypass".to_owned(),
        description: None,
        external_inputs: vec!["forge://shared/x".to_owned()],
        tags: Vec::new(),
        steps: vec![RecipeStep {
            id: "s1".to_owned(),
            capability_id: "cad.a".to_owned(),
            args: vec!["r1".to_owned()],
            depends_on: Vec::new(),
            input_bindings: BTreeMap::from([("in_a".to_owned(), "forge://shared/x".to_owned())]),
            output_bindings: BTreeMap::from([("out_a".to_owned(), "forge://shared/x".to_owned())]),
        }],
    };
    let self_report = catalog.validate_recipe(&self_bypass);
    assert!(
        !self_report.valid,
        "expected invalid: {:?}",
        self_report.issues
    );
    assert!(self_report.has_issue(ValidationIssueKind::ExternalOutputConflict));
    assert!(self_report.has_issue(ValidationIssueKind::SelfInputDependency));

    // Variant 2: missing-dependency bypass via external_inputs.
    let missing_dep_bypass = WorkflowRecipe {
        id: "ext_missing_dep".to_owned(),
        name: "External Missing Dependency Bypass".to_owned(),
        description: None,
        external_inputs: vec![
            "forge://in/seed".to_owned(),
            "forge://shared/mid".to_owned(),
        ],
        tags: Vec::new(),
        steps: vec![
            RecipeStep {
                id: "producer".to_owned(),
                capability_id: "cad.a".to_owned(),
                args: vec!["r1".to_owned()],
                depends_on: Vec::new(),
                input_bindings: BTreeMap::from([("in_a".to_owned(), "forge://in/seed".to_owned())]),
                output_bindings: BTreeMap::from([(
                    "out_a".to_owned(),
                    "forge://shared/mid".to_owned(),
                )]),
            },
            RecipeStep {
                id: "consumer".to_owned(),
                capability_id: "dcc.b".to_owned(),
                args: vec!["r2".to_owned()],
                // Missing depends_on: ["producer"], disguised via external_inputs.
                depends_on: Vec::new(),
                input_bindings: BTreeMap::from([(
                    "in_a".to_owned(),
                    "forge://shared/mid".to_owned(),
                )]),
                output_bindings: BTreeMap::from([(
                    "out_a".to_owned(),
                    "forge://out/final".to_owned(),
                )]),
            },
        ],
    };
    let dep_report = catalog.validate_recipe(&missing_dep_bypass);
    assert!(
        !dep_report.valid,
        "expected invalid: {:?}",
        dep_report.issues
    );
    assert!(dep_report.has_issue(ValidationIssueKind::ExternalOutputConflict));
    assert!(dep_report.has_issue(ValidationIssueKind::MissingInputDependency));

    // Variant 3: even with an explicit dependency edge, declaring a produced URI as external fails.
    let mut with_dep = missing_dep_bypass;
    with_dep.steps[1].depends_on.push("producer".to_owned());
    let conflict_report = catalog.validate_recipe(&with_dep);
    assert!(!conflict_report.valid);
    assert!(conflict_report.has_issue(ValidationIssueKind::ExternalOutputConflict));
    assert!(!conflict_report.has_issue(ValidationIssueKind::MissingInputDependency));
}
