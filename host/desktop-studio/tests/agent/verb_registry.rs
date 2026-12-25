use crate::verb_registry_source as verb_registry;

use std::collections::BTreeSet;

use verb_registry::{PermissionScope, VERBS, VerbArea, find, help, in_area, validate_unique};

/// Every name `run_script_text` dispatches, aliases included.
const EXPECTED: &[&str] = &[
    "query",
    "help",
    "switch_mode",
    "set_theme",
    "rebind_key",
    "focus_asset",
    "create_asset",
    "publish_cad",
    "attach_fem",
    "run_studio",
    "set_audio_fx",
    "build_level",
    "background_jobs",
    "background_cancel",
    "project_new",
    "project_open",
    "project_save",
    "project_save_as",
    "save_workspace",
    "load_session",
    "save_session",
    "checkpoint_session",
    "set_biome",
    "set_nodegraph",
    "package_game",
    "study_show",
    "study_hide",
    "study_new",
    "study_open",
    "study_save",
    "study_edit",
    "study_length",
    "study_depth",
    "study_height",
    "study_load",
    "study_support",
    "study_material",
    "study_play",
    "study_step",
    "study_walk",
    "study_reset",
    "study_cam",
    "study_cam_hide",
    "study_cam_export",
    "study_cam_verify",
    "study_link",
    "study_link_reload",
    "study_link_query",
    "study_link_close",
    "cad_new",
    "cad_dimensions",
    "cad_edit",
    "cad_undo",
    "cad_redo",
    "cad_part_export_step",
    "cad_close",
    "eda_route",
    "eda_layer",
    "eda_toggle",
    "eda_clear",
    "eda_drc",
    "eda_save",
    "eda_open",
    "eda_export",
    "eda_verify",
    "eda_doc_new_reference",
    "eda_doc_new",
    "eda_doc_add_comp",
    "eda_doc_add_net",
    "eda_doc_connect_pin",
    "eda_doc_place",
    "eda_doc_move",
    "eda_doc_translate",
    "eda_doc_rotate",
    "eda_doc_rotate_by",
    "eda_doc_keepout",
    "eda_doc_mounting_hole",
    "eda_doc_erc",
    "eda_doc_route",
    "eda_doc_drc",
    "eda_doc_clear",
    "eda_doc_save",
    "eda_doc_open",
    "eda_doc_export",
    "eda_doc_verify",
    "model_new",
    "model_open",
    "model_save",
    "model_show",
    "model_hide",
    "model_set",
    "model_subdivide",
    "model_dab",
    "model_undo",
    "model_redo",
    "daw_open",
    "daw_close",
    "daw_add_take",
    "daw_add_midi",
    "daw_import",
    "daw_record",
    "daw_track_gain",
    "daw_track_mute",
    "daw_scan_plugins",
    "daw_bounce",
    "daw_export",
    "daw_play_offline",
    "daw_play_live",
    "daw_save",
    "daw_load",
    "daw_undo",
    "daw_redo",
    "asset_gen_config",
    "asset_gen_profiles_load",
    "asset_gen_profiles_save",
    "asset_gen_provider",
    "asset_gen_generate",
    "asset_gen_to_3d",
    "asset_gen_poll",
    "asset_gen_import",
    "asset_gen_import_saved",
    "asset_gen_apply_material",
    "asset_gen_apply_scene",
    "graph_library_dir",
    "graph_new",
    "graph_kinds",
    "graph_add",
    "graph_remove",
    "graph_connect",
    "graph_rewire",
    "graph_disconnect",
    "graph_set",
    "graph_ports",
    "graph_assign",
    "graph_abort",
    "graph_undo",
    "graph_redo",
    "graph_list",
    "graph_load",
    "graph_save",
    "graph_reload",
    "graph_group_list",
    "graph_group_load",
    "graph_group_save",
    "graph_group_insert",
    "graph_group_unlink",
    "graph_slot_save_linked",
    "graph_slot_insert_linked",
    "graph_linked_scan",
    "graph_linked_stale",
    "math_graph_new",
    "math_graph_open",
    "math_graph_close",
    "math_graph_add",
    "math_graph_connect",
    "math_graph_set",
    "math_graph_export",
    "math_graph_eval",
    "math_graph_save",
    "image_import",
    "image_import_undo",
    "media_footage",
    "media_bind",
    "media_unbind",
    "media_deliver",
    "cad_sketch_cam",
    "dcc_character_bundle",
    "sim_field_study",
    "physics_sandbox",
    "lookdev_turntable",
    "dev_intel_snapshot",
    "media_mograph",
    "audio_game_cues",
    "geo_terrain",
    "eda_thermal",
    "dcc_game_bundle",
    "texture_pbr_bake",
    "cad_assembly_bom",
    "sim_control_study",
    "dev_asset_lineage",
    "dev_asset_bundle_export",
    "dev_asset_bundle_import",
    "media_nle_delivery",
    "cad_fem_study",
    "dcc_lod_chain",
    "sim_matrix_sweep",
    "sim_crash_telemetry",
    "image_color_sheet",
    "audio_spectral",
    "dev_diagnostics",
    "destruction_fracture_bridge",
    "physics_destruction_fracture",
    "fluid_sim_bridge",
    "sim_fluid",
    "adaptive_render_bridge",
    "lookdev_adaptive_render",
    "crash_race_bridge",
    "sim_crash_race",
    "crash_io_bridge",
    "sim_crash_io",
    "sculpt_path_tracer_bridge",
    "dcc_sculpt_turntable",
    "gis_cam_bridge",
    "geo_relief_cam",
    "daw_mixdown_bridge",
    "audio_daw_mixdown",
    "workflow_run",
    "workflow_run_cached",
    "workflow_diff",
    "workflow_inspect",
    "workflow_schedule",
    "workflow_report",
    "workflow_catalog",
    "eda_live_thermal",
    "geo_live_terrain",
    "dcc_live_bundle",
    "daw_live_mixdown",
    "image_live_pbr",
    "media_live_delivery",
    "dcc_live_lod",
    "cad_live_fem",
    "sim_live_case",
    "sim_live_msh",
    "viewport_mesh",
    "viewport_path_trace",
    "viewport_env",
    "viewport_env_clear",
    "viewport_material",
];

fn registered() -> Vec<&'static str> {
    VERBS
        .iter()
        .flat_map(|s| std::iter::once(s.name).chain(s.aliases.iter().copied()))
        .collect()
}

/// The quoted names in the `const <table>` slice of a dispatcher source file.
fn table<'a>(source: &'a str, table: &str) -> Vec<&'a str> {
    let start = source
        .find(&format!("const {table}:"))
        .unwrap_or_else(|| panic!("{table} not found"));
    let block = &source[start..];
    let block = &block[..block.find("];").expect("closing bracket")];
    block.split('"').skip(1).step_by(2).collect()
}

#[test]
fn every_verb_is_present_exactly_once() {
    let names = registered();
    let unique: BTreeSet<_> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len(), "duplicate names");
    assert_eq!(unique, EXPECTED.iter().copied().collect::<BTreeSet<_>>());
    assert_eq!(EXPECTED.len(), names.len());
}

#[test]
fn covers_the_iw_dispatch_tables() {
    let iw5 = include_str!("../../src/iw5_script.rs");
    let iw6 = include_str!("../../src/iw6_script.rs");
    let iw7 = include_str!("../../src/iw7_script.rs");
    let iw8 = include_str!("../../src/iw8_script.rs");
    let tables = [
        (table(iw5, "IW5_BRIDGE_VERBS"), VerbArea::Iw5Bridge),
        (table(iw6, "IW6_BRIDGE_VERBS"), VerbArea::Iw6Bridge),
        (table(iw7, "IW7_BRIDGE_VERBS"), VerbArea::Iw7Bridge),
    ];
    for (verbs, area) in tables {
        let listed: Vec<_> = in_area(area).map(|s| s.name).collect();
        assert_eq!(verbs, listed, "{area:?}");
    }
    let pairs: Vec<_> = in_area(VerbArea::Iw8Bridge)
        .flat_map(|s| [s.name, s.aliases[0]])
        .collect();
    assert_eq!(table(iw8, "IW8_BRIDGE_VERBS"), pairs);
    for (source, name) in [
        (iw5, "WORKFLOW_RUN_VERB"),
        (iw6, "WORKFLOW_RUN_CACHED_VERB"),
        (iw6, "WORKFLOW_DIFF_VERB"),
        (iw6, "WORKFLOW_INSPECT_VERB"),
        (iw7, "WORKFLOW_SCHEDULE_VERB"),
        (iw7, "WORKFLOW_REPORT_VERB"),
        (iw8, "WORKFLOW_CATALOG_VERB"),
    ] {
        let value = source
            .split_once(&format!("const {name}: &str = \""))
            .and_then(|(_, rest)| rest.split_once('"'))
            .unwrap_or_else(|| panic!("{name} not found"))
            .0;
        assert_eq!(
            find(value).map(|s| s.area),
            Some(VerbArea::Workflow),
            "{value}"
        );
    }
}

/// The board commands `eda_authoring.rs` handles are all registered.
#[test]
fn covers_the_board_authoring_commands() {
    let source = include_str!("../../src/eda_authoring.rs");
    let (_, body) = source
        .split_once("fn try_handle_eda_doc_command(")
        .expect("dispatcher");
    let (body, _) = body.split_once("_ => None").expect("last arm");
    let commands: Vec<_> = body
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|text| text.starts_with("eda_doc_"))
        .collect();
    assert_eq!(commands.len(), 11, "{commands:?}");
    for command in commands {
        assert_eq!(find(command).map(|s| s.area), Some(VerbArea::Eda));
    }
}

#[test]
fn help_lists_every_area_and_verb_and_describes_each() {
    let areas = help(None).unwrap();
    let mut names = BTreeSet::new();
    for &area in VerbArea::ALL {
        assert!(names.insert(area.name()), "{} is used twice", area.name());
        assert_eq!(find(area.name()), None, "{} is also a verb", area.name());
        let count = in_area(area).count();
        assert!(
            areas.contains(&format!("{} ({count})", area.name())),
            "{areas}"
        );
        let verbs: Vec<_> = in_area(area).map(|s| s.name).collect();
        assert_eq!(
            help(Some(area.name())).unwrap(),
            format!("{} verbs: {}", area.name(), verbs.join(", "))
        );
    }
    for spec in VERBS {
        let text = help(Some(spec.name)).unwrap();
        assert!(!text.contains('\n'), "{text}");
        for part in [
            spec.usage,
            spec.summary,
            spec.area.name(),
            spec.permission_scope.name(),
        ] {
            assert!(text.contains(part), "{text}");
        }
        for alias in spec.aliases {
            assert_eq!(help(Some(alias)).unwrap(), text);
            assert!(text.contains(alias), "{text}");
        }
    }
    for topic in ["", "nope", "CAD", "query mode"] {
        let error = help(Some(topic)).unwrap_err();
        assert!(error.contains(&format!("'{topic}'")), "{error}");
    }
}

#[test]
fn entries_are_complete() {
    for spec in VERBS {
        assert_eq!(
            spec.usage.split(' ').next(),
            Some(spec.name),
            "{}",
            spec.usage
        );
        assert!(!spec.summary.trim().is_empty(), "{}", spec.name);
    }
}

#[test]
fn looks_up_names_and_aliases() {
    let spec = find("sim_fluid").expect("alias");
    assert_eq!(spec.name, "fluid_sim_bridge");
    assert_eq!(find("fluid_sim_bridge"), Some(spec));
    assert_eq!(find("no_such_verb"), None);
    assert_eq!(find(""), None);
}

#[test]
fn every_area_lists_its_verbs() {
    let mut total = 0;
    for &area in VerbArea::ALL {
        let count = in_area(area).count();
        assert!(count > 0, "{area:?}");
        total += count;
    }
    assert_eq!(total, VERBS.len());
}

#[test]
fn permission_scopes() {
    for (name, scope) in [
        ("query", PermissionScope::ReadOnly),
        ("switch_mode", PermissionScope::ViewState),
        ("create_asset", PermissionScope::MutateDocument),
        ("media_deliver", PermissionScope::WriteOutput),
        ("asset_gen_generate", PermissionScope::External),
        ("workflow_run", PermissionScope::RunWorkflow),
        ("help", PermissionScope::ReadOnly),
        ("cad_dimensions", PermissionScope::ReadOnly),
        ("cad_edit", PermissionScope::MutateDocument),
        ("eda_doc_place", PermissionScope::MutateDocument),
        ("daw_import", PermissionScope::MutateDocument),
        ("daw_export", PermissionScope::WriteOutput),
        ("daw_record", PermissionScope::External),
        ("image_import", PermissionScope::MutateDocument),
        ("media_footage", PermissionScope::ReadOnly),
        ("media_bind", PermissionScope::MutateDocument),
        ("daw_undo", PermissionScope::MutateDocument),
        ("daw_redo", PermissionScope::MutateDocument),
        ("cad_part_export_step", PermissionScope::WriteOutput),
        ("sim_live_case", PermissionScope::WriteOutput),
        ("sim_live_msh", PermissionScope::WriteOutput),
        ("viewport_mesh", PermissionScope::MutateDocument),
        ("viewport_path_trace", PermissionScope::ViewState),
        ("viewport_env", PermissionScope::ViewState),
        ("viewport_env_clear", PermissionScope::ViewState),
        ("viewport_material", PermissionScope::ViewState),
        ("background_jobs", PermissionScope::ViewState),
        ("background_cancel", PermissionScope::ViewState),
    ] {
        assert_eq!(
            find(name).map(|s| s.permission_scope),
            Some(scope),
            "{name}"
        );
    }
}

#[test]
fn validation_rejects_duplicate_names_and_aliases() {
    assert_eq!(validate_unique(VERBS), Ok(()));
    let first = VERBS[0];
    assert!(validate_unique(&[first, first]).is_err());
    let mut shadow = VERBS[1];
    shadow.aliases = &["query"];
    let error = validate_unique(&[first, shadow]).unwrap_err();
    assert!(error.contains("query"), "{error}");
}

#[test]
fn open_part_step_is_a_single_create_only_file_verb() {
    use verb_registry::ArgumentRole;
    let name = "cad_part_export_step";
    let step = find(name).unwrap();
    assert_eq!(step.area, VerbArea::Cad);
    assert_eq!(step.permission_scope, PermissionScope::WriteOutput);
    assert_eq!(step.roles, [ArgumentRole::Destination]);
    assert_eq!(step.usage, "cad_part_export_step <path>");
    assert!(step.aliases.is_empty());
    let discovery = help(Some(name)).unwrap();
    for text in ["open CAD part", "new file", "OCCT", "write_output"] {
        assert!(discovery.contains(text), "{discovery}");
    }
    assert!(
        help(Some("cad"))
            .unwrap()
            .split_whitespace()
            .any(|word| word.trim_end_matches(',') == name)
    );
    assert!(
        help(Some("sim_live_case"))
            .unwrap()
            .contains("open Sim beam")
    );
    assert!(
        help(Some("sim_live_msh"))
            .unwrap()
            .contains("supplied Gmsh")
    );
}
