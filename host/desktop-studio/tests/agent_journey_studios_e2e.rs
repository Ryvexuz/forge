//! Track W21-C: End-to-end agent journey across studios over `broadsword-studio --agent --mcp`.
//!
//! Spawns the compiled `broadsword-studio` binary with piped stdin/stdout in an isolated
//! RAII scratch directory and drives the full new user journey over JSON-RPC 2.0:
//! 1. Discover verbs via `studio.capabilities` and permission-filtered `help [area|verb]`,
//!    confirming read-only vs scoped (`scene_mutate`) vs `--deny`-filtered visibility.
//! 2. Hit denied calls (default read-only refusal, explicit `--deny`, ungranted
//!    `destructive` and `compute` scopes, unknown verb, and path escapes including
//!    `sim_live_msh`) and verify `POLICY_DENIED`, zero budget spent, and zero side effects.
//! 3. Create, save, edit, undo, redo, and guard a real OCCT CAD part in CAD Studio using
//!    script verbs alone (`cad_new`, `cad_dimensions`, `cad_edit`, `cad_undo`, `cad_redo`).
//! 4. Run live studies across studios: `cad_live_fem` (verifying taller geometry bends
//!    further under the same load), `sim_live_case` (in Sim Analysis with `check_mesh`),
//!    and `sim_live_msh` (on a real Gmsh `.msh` fixture staged inside `--out`).
//! 5. Verify indexed artifacts, on-disk outputs, budget accounting, and persistence across
//!    closing and reopening the saved `.bssession` in a fresh `--agent --mcp` process.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, parse_json};
use desktop_studio::agent_stdio::{
    NOT_INITIALIZED, POLICY_DENIED, TOOL_BUILD_LEVEL, TOOL_CAPABILITIES, TOOL_INVOKE, TOOL_PLAYTEST,
};
use desktop_studio::agent_studio_tools::{
    TOOL_OPEN_PROJECT, TOOL_RUN_VERB, TOOL_RUN_WORKFLOW, TOOL_SAVE_PROJECT,
};

const EXPECTED_STUDY_DIRS: &[(&str, usize)] = &[
    ("part_study_artifacts/live/cad/arm_short", 2),
    ("part_study_artifacts/live/cad/arm_tall", 2),
    ("part_study_artifacts/live/sim/beam_check", 3),
    ("part_study_artifacts/live/msh/bracket", 2),
];

#[path = "agent_protocol/client.rs"]
pub mod client;
use client::{AgentSessionClient, Scratch, s, str_array};

fn assert_tools_surface_well_formed(tools: &[JsonValue]) {
    let expected: BTreeSet<&str> = [
        TOOL_CAPABILITIES,
        TOOL_BUILD_LEVEL,
        TOOL_PLAYTEST,
        TOOL_INVOKE,
        TOOL_OPEN_PROJECT,
        TOOL_SAVE_PROJECT,
        TOOL_RUN_VERB,
        TOOL_RUN_WORKFLOW,
    ]
    .into_iter()
    .collect();
    let seen: BTreeSet<&str> = tools
        .iter()
        .map(|tool| {
            let name = tool
                .get("name")
                .and_then(JsonValue::as_str)
                .expect("tool name");
            let schema = tool
                .get("inputSchema")
                .and_then(JsonValue::as_object)
                .expect("inputSchema");
            assert_eq!(
                schema.get("type").and_then(JsonValue::as_str),
                Some("object")
            );
            name
        })
        .collect();
    assert_eq!(seen, expected, "unexpected MCP tool surface");
}

#[track_caller]
fn field<'a>(reply: &'a str, key: &str) -> &'a str {
    reply
        .split(';')
        .find_map(|pair| pair.split_once('=').filter(|(k, _)| *k == key))
        .unwrap_or_else(|| panic!("missing {key}= in {reply}"))
        .1
}

#[track_caller]
fn number(reply: &str, key: &str) -> f64 {
    field(reply, key)
        .parse()
        .unwrap_or_else(|e| panic!("invalid {key}= in {reply}: {e}"))
}

fn l_bracket_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../domains/sim/fem/tests/fixtures/l_bracket.msh")
}

fn read_json_file(path: &Path) -> JsonValue {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    assert!(!text.trim().is_empty(), "{} is empty", path.display());
    parse_json(&text).unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()))
}

// Calculate changes from the two sets of physical quantities, independently of
// the solver's status string. The base TET result is stored in mm and the
// refined value in metres. The beam comparison value is a different measure.
fn verify_refinement(folder: &Path) {
    let base = read_json_file(&folder.join("beam_solution.json"));
    let manifest = read_json_file(&folder.join("case_manifest.json"));
    let fine = base
        .get("refinement")
        .expect("check_mesh should save both results");
    let array = |v: &JsonValue, key: &str| -> [f64; 3] {
        let values = v.get(key).and_then(JsonValue::as_array).expect(key);
        assert_eq!(values.len(), 3, "{key}");
        std::array::from_fn(|i| values[i].as_f64().unwrap())
    };
    let scalar = |v: &JsonValue, key: &str| v.get(key).and_then(JsonValue::as_f64).expect(key);
    let grid = array(&base, "mesh_cells");
    let refined = array(fine, "mesh_cells");
    assert_eq!(refined, grid.map(|n| 2.0 * n));
    assert!(grid.iter().all(|&n| n > 0.0));
    let peak = array(&base, "peak_position_m");
    let next = array(fine, "peak_position_m");
    let dimensions = array(&base, "dims_m");
    let stable = (0..3).all(|i| (next[i] - peak[i]).abs() <= dimensions[i] / (4.0 * refined[i]));
    assert_eq!(
        fine.get("peak_location_stable"),
        Some(&JsonValue::Bool(stable))
    );
    let tolerance = scalar(&base, "mesh_convergence_tol_pct");
    assert_eq!(tolerance, 1.0);
    let mut converged = stable;
    for (initial_key, refined_key, percent_key, scale) in [
        (
            "max_von_mises_pa",
            "max_von_mises_pa",
            "peak_change_pct",
            1.0,
        ),
        (
            "rms_von_mises_pa",
            "rms_von_mises_pa",
            "rms_change_pct",
            1.0,
        ),
        (
            "tet_max_deflection_mm",
            "max_abs_y_m",
            "max_y_change_pct",
            0.001,
        ),
        (
            "loaded_mean_deflection_m",
            "loaded_mean_deflection_m",
            "loaded_mean_change_pct",
            1.0,
        ),
    ] {
        let a = scalar(&base, initial_key) * scale;
        let b = scalar(fine, refined_key);
        assert!(a > 0.0 && b > 0.0);
        let change = 100.0 * (b - a) / a;
        let saved = scalar(fine, percent_key);
        assert!(
            (change - saved).abs() < 1e-8,
            "{percent_key} from {a} to {b}: {change} vs {saved}"
        );
        converged &= change.abs() <= tolerance;
    }
    assert_eq!(fine.get("converged"), Some(&JsonValue::Bool(converged)));
    for report in [&base, &manifest] {
        assert_eq!(
            report.get("mesh_convergence_verified"),
            Some(&JsonValue::Bool(converged))
        );
    }
    let status = if converged {
        "converged"
    } else {
        "unconverged"
    };
    assert_eq!(
        base.get("mesh_convergence_status")
            .and_then(JsonValue::as_str),
        Some(status)
    );
}

#[test]
fn agent_discovers_verbs_builds_cad_part_runs_studies_and_hits_denied_call() {
    let scratch = Scratch::new("journey");
    let out_arg = scratch.out.display().to_string();
    let orig_height: f64;
    let tall_height: f64;
    let artifacts_summary: String;

    // 1. Default fail-closed session (read_only only): discover verbs and hit a denied call.
    {
        let mut client =
            AgentSessionClient::spawn(&scratch, &["--agent", "--mcp", "--out", &out_arg]);

        let pre_init = client.request("tools/list", json_obj(vec![]));
        assert_eq!(
            pre_init
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(NOT_INITIALIZED),
            "{pre_init:?}"
        );

        client.initialize();
        assert_tools_surface_well_formed(&client.tools_list());

        let caps = client.call_tool_ok(TOOL_CAPABILITIES, json_obj(vec![]));
        assert_eq!(
            caps.get("granted_scopes").and_then(JsonValue::as_array),
            Some([s("read_only")].as_slice())
        );
        assert!(
            caps.get("verb_help")
                .and_then(JsonValue::as_str)
                .is_some_and(|t| t.contains("verb=help")),
            "{caps:?}"
        );

        let areas = client.run_verb_reply("help", &[]);
        assert!(areas.contains("cad ("), "{areas}");
        assert!(
            !areas.contains("live ("),
            "read-only session must not list live area: {areas}"
        );

        let cad_verbs = client.run_verb_reply("help", &["cad"]);
        assert_eq!(cad_verbs, "cad verbs: cad_dimensions", "{cad_verbs}");
        let dim_help = client.run_verb_reply("help", &["cad_dimensions"]);
        assert!(dim_help.contains("area cad, scope read_only"), "{dim_help}");

        for hidden in ["cad_new", "cad_live_fem", "live"] {
            let err = client.run_verb_failed("help", &[hidden]);
            assert!(
                err.contains("no area or verb"),
                "expected hidden help error for {hidden}: {err}"
            );
        }

        let (code, msg) = client.call_tool_rpc_error(
            TOOL_RUN_VERB,
            json_obj(vec![
                ("verb", s("cad_new")),
                ("args", str_array(&["occt_chamfered_block"])),
            ]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");
        assert!(msg.contains("scene_mutate"), "{msg}");
        assert_eq!(client.commands_used(), 0, "help and denied calls cost 0");
        assert!(
            !scratch.out.exists(),
            "denied call must not create output directory"
        );

        client.close();
    }

    // 2. Scoped session: discover verbs, hit denied calls, build & edit a CAD part,
    //    and run studies across CAD, Sim Analysis, and MSH study pipelines.
    {
        let mut client = AgentSessionClient::spawn(
            &scratch,
            &[
                "--agent",
                "--mcp",
                "--grant",
                "scene_mutate",
                "--deny",
                "sim_fluid",
                "--out",
                &out_arg,
            ],
        );
        client.initialize();

        // Discover verbs across studios; verify --deny hides both alias and canonical verb.
        let areas = client.run_verb_reply("help", &[]);
        for expected_area in ["cad (", "study (", "live (", "viewport ("] {
            assert!(
                areas.contains(expected_area),
                "missing {expected_area}: {areas}"
            );
        }
        let cad_verbs = client.run_verb_reply("help", &["cad"]);
        for v in [
            "cad_new",
            "cad_dimensions",
            "cad_edit",
            "cad_undo",
            "cad_redo",
            "cad_part_export_step",
            "cad_close",
        ] {
            assert!(cad_verbs.contains(v), "missing {v}: {cad_verbs}");
        }
        let live_verbs = client.run_verb_reply("help", &["live"]);
        for v in ["cad_live_fem", "sim_live_case", "sim_live_msh"] {
            assert!(live_verbs.contains(v), "missing {v}: {live_verbs}");
        }
        let study_verbs = client.run_verb_reply("help", &["study"]);
        for v in ["study_new", "study_edit", "study_save", "study_cam"] {
            assert!(study_verbs.contains(v), "missing {v}: {study_verbs}");
        }
        let viewport_verbs = client.run_verb_reply("help", &["viewport"]);
        for v in [
            "viewport_mesh",
            "viewport_path_trace",
            "viewport_env",
            "viewport_material",
        ] {
            assert!(viewport_verbs.contains(v), "missing {v}: {viewport_verbs}");
        }
        assert!(
            client
                .run_verb_reply("help", &["cad_new"])
                .contains("occt_chamfered_block")
        );
        assert!(
            client
                .run_verb_reply("help", &["cad_live_fem"])
                .contains("fix=side")
        );
        assert!(
            client
                .run_verb_reply("help", &["sim_live_case"])
                .contains("check_mesh")
        );
        assert!(
            client
                .run_verb_reply("help", &["sim_live_msh"])
                .contains("<mesh.msh>")
        );

        let iw8_verbs = client.run_verb_reply("help", &["iw8"]);
        assert!(
            !iw8_verbs.contains("fluid_sim_bridge"),
            "--deny sim_fluid must hide fluid_sim_bridge: {iw8_verbs}"
        );
        for hidden in ["sim_fluid", "fluid_sim_bridge", "daw_scan_plugins"] {
            let err = client.run_verb_failed("help", &[hidden]);
            assert!(err.contains("no area or verb"), "{hidden}: {err}");
        }

        // Denied calls must fail with POLICY_DENIED, consume zero budget, and write nothing.
        for (tool, args, want_substr) in [
            (
                TOOL_RUN_VERB,
                json_obj(vec![("verb", s("sim_fluid")), ("args", str_array(&["f"]))]),
                "denied by policy",
            ),
            (
                TOOL_RUN_VERB,
                json_obj(vec![
                    ("verb", s("fluid_sim_bridge")),
                    ("args", str_array(&["f"])),
                ]),
                "denied by policy",
            ),
            (
                TOOL_RUN_VERB,
                json_obj(vec![
                    ("verb", s("daw_scan_plugins")),
                    ("args", str_array(&[])),
                ]),
                "destructive",
            ),
            (
                TOOL_INVOKE,
                json_obj(vec![
                    ("capability_id", s("sim.fem_elasticity_solve")),
                    ("action", s("solve_static")),
                ]),
                "compute",
            ),
            (
                TOOL_RUN_VERB,
                json_obj(vec![("verb", s("no_such_verb")), ("args", str_array(&[]))]),
                "unknown verb",
            ),
            (
                TOOL_SAVE_PROJECT,
                json_obj(vec![("path", s("../escaped"))]),
                "outside --out",
            ),
            (
                TOOL_RUN_VERB,
                json_obj(vec![
                    ("verb", s("sim_live_msh")),
                    (
                        "args",
                        str_array(&[
                            "bad",
                            "../escaped.msh",
                            "steel",
                            "unit=m",
                            "fix=x_min",
                            "x_max=0:-250:0",
                        ]),
                    ),
                ]),
                "outside --out",
            ),
        ] {
            let (code, msg) = client.call_tool_rpc_error(tool, args);
            assert_eq!(code, POLICY_DENIED, "{tool}: {msg}");
            assert!(msg.contains(want_substr), "{tool}: {msg}");
        }
        assert_eq!(client.commands_used(), 0, "denied calls spent budget");
        assert!(!scratch.out.exists(), "denied calls created --out");

        // Create and save project before running live studies.
        let mut expected_commands = 0i64;
        client.run_verb_ok("project_new", &[]);
        expected_commands += 1;
        let saved =
            client.call_tool_ok(TOOL_SAVE_PROJECT, json_obj(vec![("path", s("part_study"))]));
        expected_commands += 1;
        assert_eq!(
            saved.get("unsaved").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert!(scratch.out.join("part_study.bssession").is_file());

        // CAD live FEM fails cleanly before any CAD part is open.
        let no_part = client.run_verb_failed(
            "cad_live_fem",
            &[
                "arm_none",
                "steel",
                "fix=z_min",
                "z_max=500:0:0",
                "cells=12",
            ],
        );
        expected_commands += 1;
        assert!(no_part.contains("no CAD part is open"), "{no_part}");

        // Build and edit a real OCCT CAD part in CAD Studio.
        client.run_verb_ok("switch_mode", &["cad"]);
        expected_commands += 1;
        let created = client.run_verb_reply("cad_new", &["occt_chamfered_block"]);
        expected_commands += 1;
        assert!(
            created.starts_with("CAD new occt_chamfered_block:") && created.contains("mm3"),
            "{created}"
        );

        let dims_initial = client.run_verb_reply("cad_dimensions", &[]);
        orig_height = number(&dims_initial, "h");
        assert!(orig_height > 0.0, "{dims_initial}");
        tall_height = 2.0 * orig_height;

        let edited = client.run_verb_reply("cad_edit", &["h", &tall_height.to_string()]);
        expected_commands += 1;
        assert!(edited.contains("CAD h:"), "{edited}");
        assert_eq!(
            number(&client.run_verb_reply("cad_dimensions", &[]), "h"),
            tall_height
        );

        client.run_verb_ok("cad_undo", &[]);
        expected_commands += 1;
        assert_eq!(
            number(&client.run_verb_reply("cad_dimensions", &[]), "h"),
            orig_height
        );

        client.run_verb_ok("cad_redo", &[]);
        expected_commands += 1;
        assert_eq!(
            number(&client.run_verb_reply("cad_dimensions", &[]), "h"),
            tall_height
        );

        let _ = client.run_verb_failed("cad_edit", &["h", "-1"]);
        expected_commands += 1;
        assert_eq!(
            number(&client.run_verb_reply("cad_dimensions", &[]), "h"),
            tall_height,
            "invalid edit must not alter the open part"
        );

        // Run CAD live FEM at original and doubled heights and verify physical response.
        client.run_verb_ok("cad_undo", &[]);
        expected_commands += 1;
        let short_reply = client.run_verb_reply(
            "cad_live_fem",
            &[
                "arm_short",
                "steel",
                "fix=z_min",
                "z_max=500:0:0",
                "cells=12",
            ],
        );
        expected_commands += 1;
        assert!(
            short_reply.contains("dir=part_study_artifacts/live/cad/arm_short"),
            "{short_reply}"
        );

        client.run_verb_ok("cad_redo", &[]);
        expected_commands += 1;
        let tall_reply = client.run_verb_reply(
            "cad_live_fem",
            &[
                "arm_tall",
                "steel",
                "fix=z_min",
                "z_max=500:0:0",
                "cells=12",
            ],
        );
        expected_commands += 1;
        assert!(
            tall_reply.contains("dir=part_study_artifacts/live/cad/arm_tall"),
            "{tall_reply}"
        );

        let short_disp = number(&short_reply, "max_displacement_mm");
        let tall_disp = number(&tall_reply, "max_displacement_mm");
        assert!(number(&short_reply, "tets") > 0.0, "{short_reply}");
        assert!(number(&tall_reply, "tets") > 0.0, "{tall_reply}");
        assert!(short_disp > 0.0, "{short_reply}");
        assert!(
            tall_disp > 1.5 * short_disp,
            "taller block should bend further: short={short_reply}, tall={tall_reply}"
        );
        assert!(number(&tall_reply, "approx_peak_mpa") > 0.0, "{tall_reply}");

        // Switch to Sim Studio and run the live beam study with mesh check.
        client.run_verb_ok("switch_mode", &["sim"]);
        expected_commands += 1;
        let sim_reply = client.run_verb_reply("sim_live_case", &["beam_check", "check_mesh"]);
        expected_commands += 1;
        assert!(
            sim_reply.contains("dir=part_study_artifacts/live/sim/beam_check"),
            "{sim_reply}"
        );
        assert!(number(&sim_reply, "tets") > 0.0, "{sim_reply}");
        assert!(number(&sim_reply, "dofs") > 0.0, "{sim_reply}");
        assert!(number(&sim_reply, "max_deflection_mm") > 0.0, "{sim_reply}");
        assert!(number(&sim_reply, "max_stress_mpa") > 0.0, "{sim_reply}");
        assert_eq!(field(&sim_reply, "check_mesh"), "true", "{sim_reply}");
        verify_refinement(&scratch.out.join("part_study_artifacts/live/sim/beam_check"));

        // Stage a real Gmsh .msh fixture inside --out and run sim_live_msh through MCP.
        let staged_msh = scratch.out.join("l_bracket.msh");
        fs::copy(l_bracket_fixture(), &staged_msh).expect("copy l_bracket.msh fixture");
        let msh_reply = client.run_verb_reply(
            "sim_live_msh",
            &[
                "bracket",
                "l_bracket.msh",
                "steel",
                "unit=m",
                "fix=x_min",
                "x_max=0:-250:0",
            ],
        );
        expected_commands += 1;
        assert!(
            msh_reply.contains("dir=part_study_artifacts/live/msh/bracket"),
            "{msh_reply}"
        );
        assert!(number(&msh_reply, "tets") > 0.0, "{msh_reply}");
        assert!(
            number(&msh_reply, "max_displacement_mm") > 0.0,
            "{msh_reply}"
        );
        assert!(number(&msh_reply, "peak_mpa") > 0.0, "{msh_reply}");

        // Verify artifact index and exact command budget (read-only queries cost 0).
        artifacts_summary = client.query(&["artifacts"]);
        assert_eq!(
            artifacts_summary, "records=9;intact=9;bad=0",
            "{artifacts_summary}"
        );
        assert_eq!(
            client.commands_used(),
            expected_commands,
            "unexpected command budget usage"
        );

        let final_save = client.call_tool_ok(TOOL_SAVE_PROJECT, json_obj(vec![]));
        assert_eq!(
            final_save.get("unsaved").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(client.commands_used(), expected_commands + 1);

        client.close();
    }

    scratch.assert_contained_in_out();

    // Verify all study artifacts exist on disk, are non-empty, and parse cleanly if JSON.
    for (rel_dir, expected_count) in EXPECTED_STUDY_DIRS {
        let dir = scratch.out.join(rel_dir);
        assert!(dir.is_dir(), "missing study dir {}", dir.display());
        let files: Vec<PathBuf> = fs::read_dir(&dir)
            .expect("read study dir")
            .map(|entry| entry.expect("dir entry").path())
            .filter(|path| path.is_file())
            .collect();
        assert_eq!(
            files.len(),
            *expected_count,
            "unexpected files in {}: {files:?}",
            dir.display()
        );
        for file in files {
            let meta = fs::metadata(&file).expect("artifact metadata");
            assert!(meta.len() > 0, "empty artifact {}", file.display());
            if file.extension().and_then(|e| e.to_str()) == Some("json") {
                let _ = read_json_file(&file);
            }
        }
    }

    // 3. Reopen the saved project in a fresh --agent --mcp process and verify persistence.
    {
        let mut client = AgentSessionClient::spawn(
            &scratch,
            &[
                "--agent",
                "--mcp",
                "--grant",
                "scene_mutate",
                "--deny",
                "sim_fluid",
                "--out",
                &out_arg,
            ],
        );
        client.initialize();

        let opened = client.call_tool_ok(
            TOOL_OPEN_PROJECT,
            json_obj(vec![("path", s("part_study.bssession"))]),
        );
        assert_eq!(
            opened.get("unsaved").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            number(&client.run_verb_reply("cad_dimensions", &[]), "h"),
            tall_height,
            "reopened CAD part height did not persist"
        );
        assert_eq!(client.query(&["artifacts"]), artifacts_summary);

        let (code, msg) = client.call_tool_rpc_error(
            TOOL_RUN_VERB,
            json_obj(vec![("verb", s("sim_fluid")), ("args", str_array(&["f"]))]),
        );
        assert_eq!(code, POLICY_DENIED, "{msg}");
        assert!(msg.contains("denied by policy"), "{msg}");
        assert_eq!(
            client.commands_used(),
            1,
            "only studio.open_project should have spent budget"
        );

        client.close();
    }
}
