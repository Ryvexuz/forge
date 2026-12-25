//! A window-authored board, part and beam case continue through cold Studio agents.
//! The Study rail is a separate rectangular body with its own FEM and Game revisions.
use crate::client;

use agent_api::{JsonValue as Json, mcp::json_obj, parse_json};
use brep_kernel::occt_native::{OcctMassProps, OcctShape};
use client::{AgentSessionClient as Studio, Scratch, s};
use desktop_studio::{
    DesktopStudioApp as App,
    agent_studio_tools::{TOOL_OPEN_PROJECT, TOOL_SAVE_PROJECT},
    cad_workspace::is_occt_available,
    capability_pipeline::verify_fem_export,
    eda_board_doc::EdaBoardDocument,
    engineering_project::EngineeringProject,
    modes_ui::{ModeUiFrame, SIM_LOAD_INC_BTN, UiRect, document_buttons},
    path_requests::{AuthoringPathKind, PathKind, PathRequestKind},
    studio_shell::StudioId,
    viewport::{STUDIO_ORDER, tab_rect},
    win32_host::{HostEvent, HostKey, translate_key_down},
};
use foundation::sha256::sha256_hex;
use game_runtime::{play::FIXED_DT, win32_game::InputState};
use std::{env, fs, path::Path, process::Command};
use window_input::latency::FakeClock;

const SESSION: &str = "bench.bssession";
const BOARD: &str = "sensor board.bspcb2";
const HEIGHT_MM: f64 = 217.375;
const BLOCK: &str = "occt_chamfered_block";
const STEP: &str = "cad_part_export_step";
const BRACKET: &[u8] = include_bytes!("../../../../domains/sim/fem/tests/fixtures/l_bracket.msh");

fn studio(site: &Scratch) -> Studio {
    let mut agent = Studio::spawn(
        site,
        &[
            "--agent",
            "--mcp",
            "--grant",
            "scene_mutate",
            "--out",
            site.out.to_str().unwrap(),
        ],
    );
    agent.initialize();
    agent
}

#[track_caller]
fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split([';', ' '])
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
        .unwrap_or_else(|| panic!("no {key} in {line}"))
}

#[track_caller]
fn read(path: &Path) -> Json {
    parse_json(&fs::read_to_string(path).unwrap()).unwrap()
}

#[track_caller]
fn number(value: &Json, key: &str) -> f64 {
    value.get(key).and_then(Json::as_f64).expect(key)
}

#[track_caller]
fn string<'a>(value: &'a Json, key: &str) -> &'a str {
    value.get(key).and_then(Json::as_str).expect(key)
}

#[track_caller]
fn vector(value: &Json, key: &str) -> [f64; 3] {
    let list = value.get(key).and_then(Json::as_array).expect(key);
    assert_eq!(list.len(), 3);
    std::array::from_fn(|i| list[i].as_f64().unwrap())
}

#[track_caller]
fn close(value: f64, expected: f64, tolerance: f64) {
    assert!(
        (value - expected).abs() <= tolerance,
        "{value} vs {expected} ± {tolerance}"
    );
}

struct Window {
    app: App,
    clock: FakeClock,
}
impl Window {
    fn send(&mut self, event: HostEvent) {
        assert!(
            self.app.handle_window_event(event, &self.clock).0,
            "{event:?}"
        );
    }

    fn tab(&mut self, studio: StudioId) {
        let (x, y, w, h) = tab_rect(STUDIO_ORDER.iter().position(|id| *id == studio).unwrap());
        self.send(HostEvent::Click {
            x: x + w / 2,
            y: y + h / 2,
        });
        assert_eq!(self.app.active_studio, studio);
    }

    fn click(&mut self, rect: UiRect) {
        let r = ModeUiFrame::from_layout(self.app.framebuffer().layout()).rect(rect);
        self.send(HostEvent::ViewportPointerDown {
            x: r.x + r.w / 2,
            y: r.y + r.h / 2,
            right_button: false,
            shift: false,
        });
        self.send(HostEvent::ViewportPointerUp);
    }

    fn button(&mut self, label: &str) {
        let choice = document_buttons(self.app.active_studio)
            .iter()
            .find(|b| b.label == label)
            .expect(label);
        self.click(choice.rect);
    }

    fn key(&mut self, vk: u8, ctrl: bool, shift: bool) {
        self.send(
            translate_key_down(HostKey {
                vk: vk.into(),
                ctrl,
                shift,
                captured: self.app.project_prompt().is_some() || self.app.command_palette.is_open(),
                ..Default::default()
            })
            .unwrap(),
        );
    }

    fn replace(&mut self, count: usize, text: &str) {
        for _ in 0..count {
            self.key(0x08, false, false);
        }
        for ch in text.chars() {
            self.send(HostEvent::TextChar(ch));
        }
        self.key(0x0d, false, false);
    }

    fn command(&mut self, label: &str, verb: &str, text: &str) {
        self.button(label);
        let (name, suggested) = self.app.command_palette.argument_entry().unwrap();
        assert_eq!(name, verb);
        self.replace(suggested.chars().count(), text);
        assert!(
            !self.app.command_palette.is_open(),
            "{verb}: {}",
            self.app.mode_status
        );
    }

    fn path(&mut self, kind: impl Into<PathKind>, path: &Path) {
        assert_eq!(
            self.app.path_requests.path_kind(),
            Some(kind.into()),
            "{}",
            self.app.mode_status
        );
        let n = self.app.path_requests.text().unwrap().chars().count();
        self.replace(n, path.to_str().unwrap());
        assert!(
            !self.app.path_requests.is_active(),
            "{}",
            self.app.mode_status
        );
        assert_eq!(self.app.path_requests.last_completed().unwrap().path, path);
    }
}

// Four equal chamfers cut triangular prisms off the vertical corners.
// Recover both the volume and the surface area without a second CAD build.
fn check_step(file: &Path, [w, d, c]: [f64; 3]) -> OcctMassProps {
    let loaded = OcctShape::from_step_file(file, true).unwrap();
    assert_eq!(loaded.root_count, 1);
    assert_eq!(loaded.file_unit, "millimetre");
    assert!(loaded.shape.is_valid().unwrap());
    let counts = loaded.shape.counts().unwrap();
    assert_eq!((counts.solids, counts.faces), (1, 10));
    let mass = loaded.shape.mass_properties().unwrap();
    for (i, extent) in [w, d, HEIGHT_MM].into_iter().enumerate() {
        close(mass.bbox_max[i] - mass.bbox_min[i], extent, 1e-4);
    }
    let area = w * d - 2. * c * c;
    let perimeter = 2. * (w + d) - 4. * c * (2. - 2_f64.sqrt());
    close(mass.volume_mm3, area * HEIGHT_MM, 1e-4);
    close(
        mass.surface_area_mm2,
        2. * area + perimeter * HEIGHT_MM,
        1e-4,
    );
    mass
}

fn author(site: &Scratch) -> [f64; 3] {
    let mut ui = Window {
        app: App::new_cpu_preview(),
        clock: FakeClock::new(1000),
    };
    ui.tab(StudioId::Cad);
    let cad = &ui.app.workspace.interactive.cad;
    let profile = [cad.dims_m[0], cad.dims_m[2], cad.fillet_r_m].map(|v| f64::from(v) * 1000.);
    assert!(profile[2] > 0. && profile[0] != profile[1]);
    ui.command("NEW PART", "cad_new", BLOCK);
    let volume = |ui: &Window| {
        ui.app
            .cad_workspace()
            .unwrap()
            .mass_properties()
            .unwrap()
            .volume_mm3
    };
    let initial = volume(&ui);
    ui.command("EDIT DIM", "cad_edit", &format!("h {HEIGHT_MM}"));
    let edited = volume(&ui);
    assert!(edited > initial);
    ui.key(b'Z', true, false);
    close(volume(&ui), initial, 1e-5);
    ui.key(b'Y', true, false);
    close(volume(&ui), edited, 1e-5);
    let file = site.out.join("window part.step");
    ui.button("SAVE PART AS STEP");
    ui.path(AuthoringPathKind::ExportCadPartStep, &file);
    close(check_step(&file, profile).volume_mm3, edited, 1e-4);

    // Save a non-default beam load. The agent must use this panel value.
    ui.tab(StudioId::SimAnalysis);
    assert_eq!(ui.app.workspace.interactive.sim.load_kn, 12.);
    ui.click(SIM_LOAD_INC_BTN);
    assert_eq!(ui.app.workspace.interactive.sim.load_kn, 16.);

    ui.tab(StudioId::Eda);
    ui.command("NEW BOARD", "eda_doc_new", "sensor 60 40");
    for (part, location) in [
        ("R1 0805 10k 1 2", "R1 15 20 0 top"),
        ("R2 0805 22k 1 2", "R2 40 20 0 top"),
    ] {
        ui.command("ADD PART", "eda_doc_add_comp", part);
        ui.command("PLACE", "eda_doc_place", location);
    }
    for net in ["MID R1.2 R2.1", "LOOP R1.1 R2.2"] {
        ui.command("ADD NET", "eda_doc_add_net", net);
    }
    ui.button("ROUTE");
    ui.button("BOARD DRC");
    let original = ui.app.eda_board_doc().unwrap().clone();
    assert!(original.last_drc_report.as_ref().unwrap().passed);
    assert_eq!(original.schematic.nets.len(), 2);
    assert!(!original.board.traces.is_empty());
    let board = site.out.join(BOARD);
    ui.key(b'S', true, false);
    ui.path(AuthoringPathKind::SaveEdaBoard, &board);
    assert_eq!(
        fs::read_to_string(&board).unwrap(),
        original.encode_bspcb2().unwrap()
    );
    assert!(!site.out.join(SESSION).exists());
    ui.key(b'O', true, false);
    ui.path(AuthoringPathKind::OpenEdaBoard, &board);
    let saved = ui.app.eda_board_doc().unwrap();
    assert_eq!(saved.schematic, original.schematic);
    assert_eq!(saved.board, original.board);
    assert_eq!(saved.board.resolved_pads().unwrap().len(), 4);
    ui.key(b'S', true, true);
    ui.path(PathRequestKind::ProjectSaveAs, &site.out.join(SESSION));
    assert_eq!(ui.app.active_studio, StudioId::Eda);
    assert!(!ui.app.project_is_dirty(), "{}", ui.app.mode_status);
    profile
}

fn open_session(agent: &mut Studio, site: &Scratch) -> String {
    agent.call_tool_ok(TOOL_OPEN_PROJECT, json_obj(vec![("path", s(SESSION))]));
    agent.run_verb_ok("switch_mode", &["eda"]);
    let board = agent.query(&["eda_doc"]);
    let bytes = fs::read(site.out.join(BOARD)).unwrap();
    let document = EdaBoardDocument::decode_bspcb2(std::str::from_utf8(&bytes).unwrap()).unwrap();
    let digest = sha256_hex(&bytes);
    assert_eq!(field(&board, "sha256"), &digest[..12]);
    assert_eq!(field(&board, "nets"), "2");
    assert_eq!(
        field(&board, "traces"),
        document.board.traces.len().to_string()
    );
    let dimensions = agent.run_verb_reply("cad_dimensions", &[]);
    assert_eq!(field(&dimensions, "h").parse::<f64>().unwrap(), HEIGHT_MM);
    digest
}

fn thermal(agent: &mut Studio, root: &Path, revision: &str) {
    let before = agent.query(&["artifacts"]);
    let error = agent.run_verb_failed("eda_live_thermal", &["incomplete", "R1=1:0.6", "@MID=0.1"]);
    assert!(error.contains("R2"), "{error}");
    assert_eq!(agent.query(&["artifacts"]), before);
    assert!(!root.join("eda/incomplete").exists());
    // Swap only the dissipating component. Both boards carry the same explicit
    // MID current. LOOP is intentionally left at the adapter's zero default.
    for (name, left, right, expected_x) in [("left", 0.6, 0.02, 15.), ("right", 0.02, 0.6, 40.)] {
        let reply = agent.run_verb_reply(
            "eda_live_thermal",
            &[
                name,
                &format!("R1={left}:0.6"),
                &format!("R2={right}:0.6"),
                "@MID=0.1",
            ],
        );
        assert_eq!(field(&reply, "source"), "authored_board");
        assert_eq!(field(&reply, "board_sha256"), revision);
        assert_eq!(field(&reply, "defaulted_currents"), "1");
        assert_eq!(field(&reply, "drc_passed"), "true");
        let base = root.join("eda").join(name);
        let hot = read(&base.join("thermal_hotspots.json"));
        let model = hot.get("model").unwrap();
        assert_eq!(string(model, "board_sha256"), revision);
        assert_eq!(string(model, "current_model"), "full_net_per_segment");
        let defaults = model
            .get("default_zero_amp_nets")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults[0].as_str(), Some("LOOP"));
        let parts = hot.get("components").unwrap().as_array().unwrap();
        assert_eq!(parts.len(), 2);
        for (name, watts) in [("R1", left), ("R2", right)] {
            let component = parts.iter().find(|p| string(p, "refdes") == name).unwrap();
            close(number(component, "power_w"), watts, 1e-8);
        }
        let drc = read(&base.join("drc_report.json"));
        let traces = drc.get("trace_ampacity").unwrap().as_array().unwrap();
        for (net, amps) in [("MID", 0.1), ("LOOP", 0.)] {
            let mut segments = traces.iter().filter(|t| string(t, "net") == net).peekable();
            assert!(segments.peek().is_some());
            for trace in segments {
                close(number(trace, "current_a"), amps, 1e-12);
            }
        }
        let power = hot.get("power_w").unwrap();
        close(number(power, "components"), left + right, 1e-8);
        assert!(number(power, "trace_joule") > 0.);
        assert!(number(power, "energy_balance_rel_error") < 1e-6);
        let field = hot.get("field_c").unwrap();
        let xy = field.get("hotspot_mm").unwrap().as_array().unwrap();
        close(xy[0].as_f64().unwrap(), expected_x, 5.);
        close(xy[1].as_f64().unwrap(), 20., 5.);
        assert!(number(field, "max") > 25.);
    }
}

fn solid(agent: &mut Studio, root: &Path, mass: OcctMassProps) {
    agent.run_verb_ok("switch_mode", &["cad"]);
    let run = |agent: &mut Studio, name: &str, force: f64| {
        let reply = agent.run_verb_reply(
            "cad_live_fem",
            &[
                name,
                "steel",
                "fix=z_min",
                &format!("z_max={force}:0:0"),
                "cells=10",
            ],
        );
        assert_eq!(field(&reply, "source"), "open_cad_part");
        assert_eq!(field(&reply, "mesh_kind"), "voxel");
        assert_eq!(field(&reply, "stress_verified"), "false");
        assert_eq!(field(&reply, "safety_factor"), "unavailable");
        let file = root
            .join("cad")
            .join(name)
            .join(format!("{name}.cad_solid_fem.json"));
        let report = read(&file);
        let cad = report.get("cad").unwrap();
        assert_eq!(string(cad, "part_id"), BLOCK);
        close(number(cad, "exact_volume_mm3"), mass.volume_mm3, 1e-4);
        assert_eq!(number(report.get("material").unwrap(), "youngs_pa"), 205e9);
        let support = &report.get("supports").unwrap().as_array().unwrap()[0];
        let load = &report.get("loads").unwrap().as_array().unwrap()[0];
        assert_eq!(string(support, "region"), "bounding-box side z_min");
        assert_eq!(string(load, "region"), "bounding-box side z_max");
        assert_eq!(vector(load, "force_n"), [force, 0., 0.]);
        assert!(number(load, "area_mm2") > 0.);
        close(vector(support, "reaction_n")[0], -force, force * 1e-6);
        let mesh = report.get("result_mesh").unwrap();
        assert_eq!(
            string(mesh, "sha256"),
            sha256_hex(&fs::read(file.with_extension("vtk")).unwrap())
        );
        let value = number(report.get("results").unwrap(), "max_displacement_m");
        close(
            field(&reply, "max_displacement_mm").parse().unwrap(),
            value * 1e3,
            1e-6,
        );
        (number(cad, "part_revision"), value)
    };
    let (revision, first) = run(agent, "one", 250.);
    let (same, second) = run(agent, "twice", 500.);
    assert_eq!(revision, same);
    assert!(first > 0.);
    close(second, 2. * first, first * 1e-5);
}

// Compare mean displacement of the loaded face with the small-deflection
// cantilever formula. Full 3D elasticity includes transverse shear and end
// effects. A good displacement comparison cannot validate a local peak.
fn cantilever(solution: &Json, [length, height, width]: [f64; 3], force: f64) -> f64 {
    assert_eq!(string(solution, "support_model"), "clamped_face");
    assert_eq!(string(solution, "load_location"), "tip_face");
    for (actual, expected) in vector(solution, "dims_m")
        .into_iter()
        .zip([length, height, width])
    {
        close(actual, expected, 1e-12);
    }
    close(number(solution, "load_kn") * 1e3, force, 1e-8);
    assert_eq!(number(solution, "youngs_modulus_pa"), 200e9);
    let inertia = width * height.powi(3) / 12.;
    let displacement = force * length.powi(3) / (3. * 200e9 * inertia);
    close(
        number(solution, "beam_tip_deflection_mm") / 1e3,
        displacement,
        displacement * 1e-6,
    );
    close(
        number(solution, "loaded_mean_deflection_m"),
        displacement,
        0.05 * displacement,
    );
    close(vector(solution, "applied_force_n")[1], -force, 1e-5);
    close(vector(solution, "left_reaction_n")[1], force, 1e-4);
    close(
        vector(solution, "reaction_moment_about_origin_nm")[2],
        force * length,
        1e-3,
    );
    for key in ["stress_verified", "safety_factor_verified"] {
        assert_eq!(solution.get(key).and_then(Json::as_bool), Some(false));
    }
    displacement
}

fn beam(agent: &mut Studio, root: &Path) {
    agent.run_verb_ok("switch_mode", &["sim"]);
    let reply = agent.run_verb_reply("sim_live_case", &["changed", "check_mesh"]);
    assert_eq!(field(&reply, "source"), "sim_beam");
    assert_eq!(field(&reply, "result_mesh"), "base");
    assert_eq!(field(&reply, "safety_factor_verified"), "false");
    let folder = root.join("sim/changed");
    let base = read(&folder.join("beam_solution.json"));
    let manifest = read(&folder.join("case_manifest.json"));
    let expected = cantilever(&base, [2., 0.14, 0.10], 16_000.);
    let fine = base.get("refinement").unwrap();
    assert_eq!(vector(&base, "mesh_cells"), [16., 2., 2.]);
    let cells = vector(fine, "mesh_cells");
    assert_eq!(cells, [32., 4., 4.]);
    close(
        number(fine, "loaded_mean_deflection_m"),
        expected,
        0.05 * expected,
    );
    close(vector(fine, "left_reaction_n")[1], 16_000., 1e-4);
    let dims = vector(&base, "dims_m");
    let coarse_peak = vector(&base, "peak_position_m");
    let fine_peak = vector(fine, "peak_position_m");
    let stable = (0..3).all(|i| (fine_peak[i] - coarse_peak[i]).abs() <= dims[i] / (4. * cells[i]));
    assert_eq!(
        fine.get("peak_location_stable").and_then(Json::as_bool),
        Some(stable)
    );
    let mut converged = stable;
    assert_eq!(number(&base, "mesh_convergence_tol_pct"), 1.);
    for (key, delta) in [
        ("loaded_mean_deflection_m", "loaded_mean_change_pct"),
        ("max_abs_y_m", "max_y_change_pct"),
        ("max_von_mises_pa", "peak_change_pct"),
        ("rms_von_mises_pa", "rms_change_pct"),
    ] {
        let a = number(&base, key);
        let b = number(fine, key);
        assert!(a > 0. && b > 0.);
        let change = 100. * (b - a) / a;
        close(number(fine, delta), change, 1e-8);
        converged &= change.abs() <= 1.;
    }
    assert_eq!(
        fine.get("converged").and_then(Json::as_bool),
        Some(converged)
    );
    assert_eq!(field(&reply, "converged"), converged.to_string());
    assert_eq!(
        string(&base, "mesh_convergence_status"),
        if converged {
            "converged"
        } else {
            "unconverged"
        }
    );
    assert_ne!(number(fine, "max_abs_y_m"), number(&base, "max_abs_y_m"));
    for (mesh, key) in [
        (&base, "max_deflection_mm"),
        (fine, "refined_max_deflection_mm"),
    ] {
        close(
            field(&reply, key).parse().unwrap(),
            number(mesh, "max_abs_y_m") * 1e3,
            1e-5,
        );
    }
    assert_eq!(number(&manifest, "load_kn"), 16.);
    for key in [
        "refinement",
        "mesh_convergence_status",
        "safety_factor_verified",
        "stress_verified",
    ] {
        assert_eq!(manifest.get(key), base.get(key));
    }
    assert_eq!(
        field(&reply, "mesh_convergence_status"),
        string(&base, "mesh_convergence_status")
    );
}

fn imported_bracket(agent: &mut Studio, site: &Scratch, root: &Path) {
    fs::write(site.out.join("original.msh"), BRACKET).unwrap();
    let args = [
        "bracket",
        "original.msh",
        "steel",
        "unit=m",
        "fix=x_min",
        "x_max=0:-250:0",
    ];
    let mut bad = args;
    bad[3] = "unit=inch";
    let before = site.entries();
    let error = agent.run_verb_failed("sim_live_msh", &bad);
    assert!(error.contains("unsupported length unit"), "{error}");
    assert_eq!(site.entries(), before);
    let reply = agent.run_verb_reply("sim_live_msh", &args);
    let sha = sha256_hex(BRACKET);
    assert_eq!(field(&reply, "source_sha256"), sha);
    assert_eq!(field(&reply, "input_length_unit"), "m");
    assert!(
        reply.contains("mesh-dependent") && reply.contains("no safety factor"),
        "{reply}"
    );
    let path = root.join("msh/bracket/bracket.msh_study.json");
    let msh = read(&path);
    assert_eq!(string(&msh, "source_sha256"), sha);
    assert_eq!(string(msh.get("mesh").unwrap(), "topology"), "tet4");
    assert_eq!(string(msh.get("units").unwrap(), "input_length_unit"), "m");
    let support = &msh.get("supports").unwrap().as_array().unwrap()[0];
    let load = &msh.get("loads").unwrap().as_array().unwrap()[0];
    assert_eq!(string(support, "region"), "bounding-box side x_min");
    assert_eq!(string(load, "region"), "bounding-box side x_max");
    assert_eq!(vector(load, "force_n"), [0., -250., 0.]);
    close(vector(support, "reaction_n")[1], 250., 1e-4);
    let vtk = fs::read_to_string(path.with_extension("vtk")).unwrap();
    assert!(vtk.lines().nth(1).unwrap().contains(&sha));
}

const DEFERRED_INPUT: &str = "FORGE_W29_DEFERRED_INPUT";

fn deferred(input: &Path) {
    assert!(!is_occt_available());
    let site = Scratch::new("deferred");
    fs::create_dir(&site.out).unwrap();
    for name in [SESSION, BOARD] {
        fs::copy(input.join(name), site.out.join(name)).unwrap();
    }
    let mut agent = studio(&site);
    open_session(&mut agent, &site);
    agent.run_verb_ok("switch_mode", &["cad"]);
    let before = site.entries();
    let saved = fs::read(site.out.join(SESSION)).unwrap();
    let dimensions = agent.run_verb_reply("cad_dimensions", &[]);
    for (verb, args) in [
        ("cad_edit", &["h", "300"][..]),
        (STEP, &["deferred.step"][..]),
        (
            "cad_live_fem",
            &[
                "unavailable",
                "steel",
                "fix=z_min",
                "z_max=250:0:0",
                "cells=10",
            ][..],
        ),
    ] {
        let error = agent.run_verb_failed(verb, args);
        assert!(error.contains("OCCT"), "{verb}: {error}");
        assert_eq!(agent.run_verb_reply("cad_dimensions", &[]), dimensions);
        assert_eq!(site.entries(), before);
    }
    agent.close();
    assert_eq!(fs::read(site.out.join(SESSION)).unwrap(), saved);
    site.assert_contained_in_out();
}

#[test]
fn window_part_board_and_beam_continue_in_cold_studio_processes() {
    // The shared MCP client reads from the environment of its parent.
    // Change OCCT lookup only for an isolated copy of this test process.
    if let Some(input) = env::var_os(DEFERRED_INPUT) {
        deferred(Path::new(&input));
        println!("DEFERRED_SESSION_VERIFIED");
        return;
    }
    assert!(is_occt_available());
    let site = Scratch::new("engineering");
    fs::create_dir(&site.out).unwrap();
    let profile = author(&site);
    let without = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            &crate::child_test::exact(
                module_path!(),
                "window_part_board_and_beam_continue_in_cold_studio_processes",
            ),
            "--nocapture",
        ])
        .env(DEFERRED_INPUT, &site.out)
        .env("FORGE_OCCT_DIR", "__disabled_occt__")
        .env("FORGE_OCCT_BRIDGE_DIR", "__disabled_occt_bridge__")
        .output()
        .unwrap();
    assert!(
        without.status.success()
            && String::from_utf8_lossy(&without.stdout).contains("DEFERRED_SESSION_VERIFIED"),
        "{}\n{}",
        String::from_utf8_lossy(&without.stdout),
        String::from_utf8_lossy(&without.stderr)
    );

    let mut agent = studio(&site);
    let revision = open_session(&mut agent, &site);
    let dims = agent.run_verb_reply("cad_dimensions", &[]);
    agent.run_verb_ok(STEP, &["agent part.step"]);
    let mass = check_step(&site.out.join("agent part.step"), profile);
    let root = site.out.join("bench_artifacts/live");
    thermal(&mut agent, &root, &revision);
    solid(&mut agent, &root, mass);
    beam(&mut agent, &root);
    imported_bracket(&mut agent, &site, &root);
    // Two seven-file thermal runs, two solid runs, one beam and one MSH.
    let inventory = agent.query(&["artifacts"]);
    assert_eq!(inventory, "records=23;intact=23;bad=0");
    agent.call_tool_ok(TOOL_SAVE_PROJECT, json_obj(vec![]));
    agent.close();

    let mut next = studio(&site);
    assert_eq!(open_session(&mut next, &site), revision);
    assert_eq!(next.run_verb_reply("cad_dimensions", &[]), dims);
    assert_eq!(next.query(&["artifacts"]), inventory);
    next.run_verb_ok(STEP, &["reopened.step"]);
    close(
        check_step(&site.out.join("reopened.step"), profile).volume_mm3,
        mass.volume_mm3,
        1e-4,
    );
    next.close();
    site.assert_contained_in_out();
}

// Keep the outer container valid so the loader must reject the mismatched
// geometry revision in the actual, previously solved FEM record.
fn with_old_analysis(saved: &[u8], old: &[u8]) -> Vec<u8> {
    use foundation::serial::{Envelope, Value, decode_binary, encode_binary};
    let mut envelope = Envelope::from_value(&decode_binary(saved).unwrap()).unwrap();
    let Value::Map(fields) = &mut envelope.data else {
        panic!("missing study fields")
    };
    let Some(Value::Bytes(fem)) = fields.get_mut("fem") else {
        panic!("missing FEM record")
    };
    assert_ne!(fem.as_slice(), old);
    *fem = old.to_vec();
    fields.remove("digest").unwrap();
    let digest = sha256_hex(&encode_binary(&Value::Map(fields.clone())).unwrap());
    fields.insert("digest".into(), Value::Str(digest));
    encode_binary(&envelope.to_value()).unwrap()
}

#[test]
fn reopened_study_binds_the_edited_rail_to_its_fem_and_moving_body() {
    let site = Scratch::new("engineering-rail");
    let mut editor = studio(&site);
    editor.run_verb_ok("switch_mode", &["cad"]);
    editor.run_verb_ok("study_new", &[]);
    editor.run_verb_ok("study_save", &["original.bs"]);
    editor.run_verb_ok(
        "study_edit",
        &["1600", "90", "130", "1.25", "cantilever", "steel"],
    );
    editor.run_verb_ok("study_save", &["long rail.bs"]);
    let written = editor.query(&["study"]);
    editor.close();

    let original = EngineeringProject::open(&site.out.join("original.bs")).unwrap();
    let file = site.out.join("long rail.bs");
    let bytes = fs::read(&file).unwrap();
    let mut project = EngineeringProject::open(&file).unwrap();
    assert_eq!(project.encode().unwrap(), bytes);
    assert!(project.geometry_revision() > original.geometry_revision());
    assert_eq!(project.spec().dims_mm, [1600., 90., 130.]);
    let part = project.document().verified_part("rail").unwrap();
    verify_fem_export(part, project.fem_bytes()).unwrap();
    let stale = verify_fem_export(part, original.fem_bytes()).unwrap_err();
    assert!(stale.contains("geometry_revision"), "{stale}");
    fs::write(
        site.out.join("stale.bs"),
        with_old_analysis(&bytes, original.fem_bytes()),
    )
    .unwrap();

    let text = std::str::from_utf8(project.fem_bytes()).unwrap();
    let fem = parse_json(text).unwrap();
    let step_hash = sha256_hex(project.step_bytes());
    assert_eq!(string(&fem, "step_sha256"), step_hash);
    assert_eq!(field(&written, "step_sha256"), step_hash);
    assert_eq!(
        field(&written, "fem_sha256"),
        sha256_hex(project.fem_bytes())
    );
    assert_eq!(string(&fem, "source_unit"), "mm");
    assert_eq!(string(&fem, "source_up_axis"), "Z");
    assert_eq!(string(&fem, "unit"), "m");
    assert_eq!(string(&fem, "up_axis"), "Y");
    // CAD uses length-depth-height. The solver and body are Y-up.
    let [x, y, z] = [1.6, 0.13, 0.09];
    cantilever(&fem, [x, y, z], 1250.);
    let mass = x * y * z * 7850.;
    let inertia = [y * y + z * z, x * x + z * z, x * x + y * y].map(|s| s * mass / 12.);
    let level = project.level();
    let source = level.source();
    assert_eq!(&source.part, part);
    assert_eq!(level.entity().asset_version, part.source.version);
    close(source.desc.mass_kg, mass, 1e-10);
    close(level.entity().mass_kg, mass, 1e-10);
    close(level.body().kind.mass(), mass, 1e-10);
    let actual = level.body().kind.inertia_local().to_array();
    for (axis, extent) in [x, y, z].into_iter().enumerate() {
        close(source.desc.half_extents_m[axis], extent / 2., 1e-12);
        close(source.desc.inertia_diag[axis], inertia[axis], 1e-10);
        close(actual[axis], inertia[axis], 1e-10);
    }
    let preview_sf = 250e6 / number(&fem, "max_von_mises_pa");
    close(
        source.desc.fem_safety_factor.unwrap(),
        preview_sf,
        preview_sf * 1e-10,
    );

    let mut cold = studio(&site);
    cold.run_verb_ok("switch_mode", &["cad"]);
    cold.run_verb_ok("study_open", &["long rail.bs"]);
    assert_eq!(cold.query(&["study"]), written);
    let dt = f64::from(FIXED_DT);
    // The rail study spawns at y=1.8 m with a 12.96 N s upward impulse.
    // Gravity is applied before advancing the body on each fixed tick.
    for tick in 1..=3 {
        project.step(&InputState::default()).unwrap();
        let k = f64::from(tick);
        let velocity = 12.96 / mass - 9.81 * dt * k;
        let y_m = 1.8 + dt * k * 12.96 / mass - 9.81 * dt * dt * k * (k + 1.) / 2.;
        close(project.level().entity().vel[1], velocity, 1e-10);
        close(project.level().entity().pos[1], y_m, 1e-10);
        cold.run_verb_ok("study_step", &["1"]);
        let state = cold.query(&["study"]);
        assert_eq!(field(&state, "tick"), tick.to_string());
        close(field(&state, "mass_kg").parse().unwrap(), mass, 1e-10);
        close(field(&state, "y_m").parse().unwrap(), y_m, 1e-10);
    }
    let running = cold.query(&["study"]);
    let error = cold.run_verb_failed("study_open", &["stale.bs"]);
    assert!(error.contains("geometry_revision"), "{error}");
    assert_eq!(cold.query(&["study"]), running);
    cold.close();
    assert_eq!(fs::read(file).unwrap(), bytes);
    site.assert_contained_in_out();
}
