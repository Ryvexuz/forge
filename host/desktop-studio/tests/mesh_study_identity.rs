//! Witness the same imported mesh at choice, solve and publication.
#[path = "agent_protocol/client.rs"]
pub mod client;

use agent_api::mcp::json_obj;
use client::{AgentSessionClient, Scratch, s};
use desktop_studio::{
    DesktopStudioApp as App,
    agent_studio_tools::TOOL_SAVE_PROJECT,
    msh_study::{MAX_DOFS, MAX_MSH_FILE_BYTES, load_msh_file},
    path_requests::AuthoringPathKind,
    studio_shell::StudioId,
    win32_host::{HostEvent, HostKey, translate_key_down},
};
use fem::TetMesh;
use foundation::{
    json::{JsonValue, parse_json},
    sha256::sha256_hex,
};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

const BRACKET: &str = include_str!("../../../domains/sim/fem/tests/fixtures/l_bracket.msh");
const SETTINGS: &str = "steel unit=m fix=x_min x_max=0:-250:0";

fn project(site: &Scratch) -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    app.save_project_as(&site.cwd.join("study.bssession"))
        .unwrap();
    app
}

fn args(file: &Path) -> String {
    format!("bracket \"{}\" {SETTINGS}", file.display())
}

fn report(site: &Scratch) -> PathBuf {
    site.cwd
        .join("study_artifacts/live/msh/bracket/bracket.msh_study.json")
}

fn prompt(app: &mut App, file: &Path) {
    app.open_path_request(AuthoringPathKind::ImportMshMesh, file.display().to_string());
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(!app.path_requests.is_active(), "{}", app.mode_status);
    let (verb, default) = app.command_palette.argument_entry().unwrap();
    assert_eq!(verb, "sim_live_msh");
    assert!(default.contains("unit=mm"));
}

fn key(app: &mut App, vk: u8, ctrl: bool) {
    let event = translate_key_down(HostKey {
        vk: vk.into(),
        ctrl,
        captured: true,
        ..HostKey::default()
    })
    .unwrap();
    app.handle_event(event).unwrap();
}

fn submit(app: &mut App, file: &Path) -> bool {
    key(app, b'U', true);
    for ch in args(file).chars() {
        app.handle_event(HostEvent::TextChar(ch)).unwrap();
    }
    assert_eq!(app.command_palette.argument_entry().unwrap().1, args(file));
    key(app, 0x0d, false);
    let Some((_, suffix)) = app.mode_status.rsplit_once('#') else {
        return false;
    };
    let job = suffix.trim_end_matches(')').parse().unwrap();
    let outcome = app.bg_pool.take_job(job).unwrap().wait();
    app.step_and_render().unwrap();
    outcome.succeeded
}

fn changed_bracket() -> String {
    // Both versions are valid. A length-only source check cannot tell them apart.
    let changed = BRACKET.replace("0.008 ", "0.009 ");
    assert_ne!(changed, BRACKET);
    assert_eq!(changed.len(), BRACKET.len());
    changed
}

#[test]
fn prompted_same_size_same_mtime_rewrite_cannot_replace_a_prior_result() {
    let site = Scratch::new("mesh-change");
    let mut app = project(&site);
    let file = site.cwd.join("L bracket's.msh");
    fs::write(&file, BRACKET).unwrap();
    app.run_script_text(&format!("sim_live_msh {}", args(&file)))
        .unwrap();
    let original_report = fs::read(report(&site)).unwrap();
    let db = app.workspace.context.doc.db.clone();
    let original_mesh = fs::read(report(&site).with_extension("vtk")).unwrap();
    prompt(&mut app, &file);
    let stamp = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, changed_bracket()).unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), stamp);
    assert!(!load_msh_file(&file, true).unwrap().tets.is_empty());
    assert!(!submit(&mut app, &file), "{}", app.mode_status);
    assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
    assert_eq!(fs::read(report(&site)).unwrap(), original_report);
    assert_eq!(
        fs::read(report(&site).with_extension("vtk")).unwrap(),
        original_mesh
    );
    assert!(app.workspace.context.doc.db.records().eq(db.records()));
    assert_eq!(app.check_project_artifacts().unwrap().intact, 2);
}

#[test]
fn a_prompt_cannot_silently_switch_to_another_file_with_identical_bytes() {
    let site = Scratch::new("mesh-other-path");
    let mut app = project(&site);
    let original = site.cwd.join("picked.msh");
    let other = site.cwd.join("other.msh");
    fs::write(&original, BRACKET).unwrap();
    fs::copy(&original, &other).unwrap();
    prompt(&mut app, &original);
    assert!(!submit(&mut app, &other), "{}", app.mode_status);
    assert!(app.mode_status.contains("changed"), "{}", app.mode_status);
    assert!(app.artifact_index().unwrap().is_empty());
    assert!(!report(&site).exists());
}

#[test]
fn cancelling_or_replacing_the_prompt_does_not_pin_a_later_study() {
    let site = Scratch::new("mesh-cancel");
    let mut app = project(&site);
    let file = site.cwd.join("candidate.msh");
    fs::write(&file, BRACKET).unwrap();
    app.open_path_request(AuthoringPathKind::ImportMshMesh, file.display().to_string());
    app.handle_event(HostEvent::TextEscape).unwrap();
    assert!(!app.command_palette.is_open());
    prompt(&mut app, &file);
    key(&mut app, 0x1b, false);
    assert!(app.command_palette.argument_entry().is_none());
    assert!(app.artifact_index().unwrap().is_empty());
    fs::write(&file, changed_bracket()).unwrap();
    // A fresh argument entry in the same palette has no browser selection.
    key(&mut app, 0x09, false);
    assert!(submit(&mut app, &file), "{}", app.mode_status);
    let first = fs::read(report(&site)).unwrap();
    prompt(&mut app, &file);
    fs::write(&file, BRACKET).unwrap();
    prompt(&mut app, &file);
    assert!(submit(&mut app, &file), "{}", app.mode_status);
    assert_ne!(fs::read(report(&site)).unwrap(), first);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 2);
}

#[track_caller]
fn value<'a>(json: &'a JsonValue, key: &str) -> &'a JsonValue {
    json.get(key)
        .unwrap_or_else(|| panic!("missing mesh report field {key}"))
}

#[test]
fn prompted_bracket_records_exact_input_units_and_the_applied_nodes_and_faces() {
    let site = Scratch::new("mesh-result");
    let mut app = project(&site);
    let file = site.cwd.join("my bracket.msh");
    fs::write(&file, BRACKET).unwrap();
    let mesh = load_msh_file(&file, true).unwrap();
    prompt(&mut app, &file);
    assert!(submit(&mut app, &file), "{}", app.mode_status);
    let visible: String = app.mode_status.chars().take(44).collect();
    assert!(
        visible.contains("stress") && visible.contains("mesh-dependent"),
        "{visible}"
    );
    let text = fs::read_to_string(report(&site)).unwrap();
    let json = parse_json(&text).unwrap();
    let digest = sha256_hex(BRACKET.as_bytes());
    assert_eq!(value(&json, "source").as_str(), Some("my bracket.msh"));
    assert_eq!(
        value(&json, "source_sha256").as_str(),
        Some(digest.as_str())
    );
    assert_eq!(value(&json, "source_bytes").as_usize(), Some(BRACKET.len()));
    let units = value(&json, "units");
    assert_eq!(value(units, "input_length_unit").as_str(), Some("m"));
    let details = value(&json, "mesh");
    assert_eq!(value(details, "topology").as_str(), Some("tet4"));
    assert_eq!(
        value(details, "dofs").as_usize(),
        Some(3 * mesh.nodes.len())
    );
    assert_eq!(value(details, "max_dofs").as_usize(), Some(MAX_DOFS));
    let expected_nodes: Vec<_> = mesh
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(id, p)| (p.x == 0.0).then_some(id))
        .collect();
    let mut expected_faces = Vec::new();
    for tet in &mesh.tets {
        let mut tip: Vec<_> = tet
            .iter()
            .copied()
            .filter(|&id| mesh.nodes[id].x == 0.1)
            .collect();
        if tip.len() == 3 {
            tip.sort_unstable();
            expected_faces.push(tip);
        }
    }
    expected_faces.sort_unstable();
    assert!(!expected_nodes.is_empty() && !expected_faces.is_empty());
    let support = &value(&json, "supports").as_array().unwrap()[0];
    let load = &value(&json, "loads").as_array().unwrap()[0];
    assert_eq!(
        value(support, "region").as_str(),
        Some("bounding-box side x_min")
    );
    assert_eq!(
        value(load, "region").as_str(),
        Some("bounding-box side x_max")
    );
    let ids = |array: &JsonValue| {
        array
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_usize().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(value(support, "node_indices")), expected_nodes);
    let faces: Vec<_> = value(load, "face_node_indices")
        .as_array()
        .unwrap()
        .iter()
        .map(ids)
        .collect();
    assert_eq!(faces, expected_faces);
    assert_eq!(
        value(load, "force_n").as_array().unwrap()[1].as_f64(),
        Some(-250.0)
    );
    for ext in ["json", "vtk"] {
        let uri = format!("sim://msh_study/bracket/bracket.msh_study.{ext}");
        let record = app.workspace.context.doc.db.get_by_uri(&uri).unwrap();
        assert_eq!(record.metadata["source_sha256"], digest);
        assert_eq!(record.metadata["input_length_unit"], "m");
        assert_eq!(
            record.payload.as_slice(),
            fs::read(report(&site).with_extension(ext)).unwrap()
        );
    }
    let vtk = fs::read_to_string(report(&site).with_extension("vtk")).unwrap();
    assert!(vtk.lines().nth(1).unwrap().contains(&digest));
}

fn gmsh22(mesh: &TetMesh) -> String {
    let mut src = format!(
        "$MeshFormat\n2.2 0 8\n$EndMeshFormat\n$Nodes\n{}\n",
        mesh.nodes.len()
    );
    for (index, p) in mesh.nodes.iter().enumerate() {
        writeln!(src, "{} {} {} {}", index + 1, p.x, p.y, p.z).unwrap();
    }
    writeln!(src, "$EndNodes\n$Elements\n{}", mesh.tets.len()).unwrap();
    for (index, tet) in mesh.tets.iter().enumerate() {
        let [a, b, c, d] = tet.map(|id| id + 1);
        writeln!(src, "{} 4 0 {a} {b} {c} {d}", index + 1).unwrap();
    }
    src.push_str("$EndElements\n");
    src
}

#[test]
fn rejected_units_named_regions_rotated_side_and_hex_never_publish() {
    let site = Scratch::new("mesh-negative");
    let mut app = project(&site);
    let file = site.cwd.join("candidate.msh");
    fs::write(&file, BRACKET).unwrap();
    let check = |app: &mut App, options: &str, want: &str| {
        let line = format!(
            "sim_live_msh bracket \"{}\" steel {options}",
            file.display()
        );
        let error = app.run_script_text(&line).unwrap_err();
        assert!(error.contains(want), "{error}");
        assert!(app.artifact_index().unwrap().is_empty());
        assert!(!report(&site).exists());
    };
    check(
        &mut app,
        "unit=inch fix=x_min x_max=0:-10:0",
        "unsupported length unit",
    );
    check(
        &mut app,
        "unit=m unit=mm fix=x_min x_max=0:-10:0",
        "given twice",
    );
    check(&mut app, "unit=m fix=clamp x_max=0:-10:0", "bad side");
    // A 45 degree rotation leaves extrema along edges, without any
    // exterior triangle entirely on the requested load plane.
    let mut rotated = TetMesh::structured_box(1.0, 1.0, 1.0, 2, 1, 1);
    for p in &mut rotated.nodes {
        let (x, y) = (p.x, p.y);
        p.x = (x - y) * std::f64::consts::FRAC_1_SQRT_2;
        p.y = (x + y) * std::f64::consts::FRAC_1_SQRT_2;
    }
    fs::write(&file, gmsh22(&rotated)).unwrap();
    assert_eq!(
        load_msh_file(&file, true).unwrap().tets.len(),
        rotated.tets.len()
    );
    check(
        &mut app,
        "unit=m fix=x_min x_max=0:-10:0",
        "selects nothing",
    );
    fs::write(
        &file,
        "$MeshFormat\n2.2 0 8\n$EndMeshFormat\n$Nodes\n8\n\
        1 0 0 0\n2 1 0 0\n3 1 1 0\n4 0 1 0\n5 0 0 1\n6 1 0 1\n7 1 1 1\n8 0 1 1\n\
        $EndNodes\n$Elements\n1\n1 5 0 1 2 3 4 5 6 7 8\n$EndElements\n",
    )
    .unwrap();
    check(
        &mut app,
        "unit=m fix=x_min x_max=0:-10:0",
        "unsupported volume element type 5",
    );
    app.open_path_request(AuthoringPathKind::ImportMshMesh, file.display().to_string());
    assert!(
        app.submit_path_request()
            .unwrap_err()
            .contains("4-node linear tetrahedra")
    );
    assert!(!app.command_palette.is_open());
}

#[test]
fn picker_and_solver_enforce_the_same_existing_input_and_dof_limits() {
    let site = Scratch::new("mesh-limits");
    let mut app = project(&site);
    let file = site.cwd.join("large.msh");
    fs::File::create(&file)
        .unwrap()
        .set_len(MAX_MSH_FILE_BYTES + 1)
        .unwrap();
    app.open_path_request(AuthoringPathKind::ImportMshMesh, file.display().to_string());
    assert!(
        app.submit_path_request()
            .unwrap_err()
            .contains("above the limit")
    );
    let mesh = TetMesh::structured_box(1.0, 1.0, 1.0, MAX_DOFS / 12, 1, 1);
    assert!(3 * mesh.nodes.len() > MAX_DOFS);
    fs::write(&file, gmsh22(&mesh)).unwrap();
    let error = app
        .run_script_text(&format!("sim_live_msh {}", args(&file)))
        .unwrap_err();
    assert!(error.contains("degrees of freedom"), "{error}");
    let error = app.submit_path_request().unwrap_err();
    assert!(error.contains("degrees of freedom"), "{error}");
    assert!(app.path_requests.is_active());
    assert!(!app.command_palette.is_open());
    assert!(app.artifact_index().unwrap().is_empty());
}

#[test]
fn stdio_agent_leads_with_the_stress_warning_and_names_the_actual_input() {
    let site = Scratch::new("mesh-agent");
    let out = site.out.display().to_string();
    let mut agent = AgentSessionClient::spawn(
        &site,
        &["--agent", "--mcp", "--grant", "scene_mutate", "--out", &out],
    );
    agent.initialize();
    agent.run_verb_ok("project_new", &[]);
    agent.call_tool_ok(TOOL_SAVE_PROJECT, json_obj(vec![("path", s("study"))]));
    fs::write(site.out.join("bracket.msh"), BRACKET).unwrap();
    let reply = agent.run_verb_reply(
        "sim_live_msh",
        &[
            "bracket",
            "bracket.msh",
            "steel",
            "unit=m",
            "fix=x_min",
            "x_max=0:-250:0",
        ],
    );
    assert_eq!(agent.query(&["artifacts"]), "records=2;intact=2;bad=0");
    agent.close();
    let warning = reply.split(';').next().unwrap();
    assert!(
        warning.contains("stress") && warning.contains("mesh-dependent"),
        "{reply}"
    );
    assert!(warning.contains("no safety factor"), "{warning}");
    assert!(
        reply.contains(&format!("source_sha256={}", sha256_hex(BRACKET.as_bytes()))),
        "{reply}"
    );
    for item in [
        "input_length_unit=m;",
        "topology=tet4;",
        "max_displacement_mm=",
        "peak_mpa=",
    ] {
        assert!(reply.contains(item), "{reply}");
    }
    assert!(!reply.contains(&out));
}
