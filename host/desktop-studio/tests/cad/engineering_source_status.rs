//! Compare engineering claims in the public host, actual panel pixels and published artifacts.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    cad_workspace::is_occt_available,
    modes_ui::{ModePanelView, render_mode_panel},
    studio_shell::StudioId,
    viewport::{StudioFramebuffer, rgb},
    win32_host::HostEvent,
};
use eda_pcb::{Layer, TraceSegment, Via};
use editor_shell::hotkey::Chord;
use foundation::json::{JsonValue, parse_json};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "engineering-evidence",
        ))
    }
    fn studio(&self, studio: StudioId) -> App {
        let mut app = App::new_cpu_preview();
        app.select_studio(studio);
        app.save_project_as(&self.0.join("sample.bssession"))
            .unwrap();
        app
    }
    fn read(&self, file: &str) -> JsonValue {
        let path = self.0.join("sample_artifacts/live").join(file);
        parse_json(&fs::read_to_string(path).unwrap()).unwrap()
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn query(app: &mut App, script: &str) -> String {
    let out = app
        .run_script_text(script)
        .unwrap_or_else(|e| panic!("{script} failed: {e}"));
    out.queries.last().unwrap().1.clone()
}

fn field<'a>(reply: &'a str, name: &str) -> &'a str {
    reply
        .split(';')
        .filter_map(|part| part.split_once('='))
        .find_map(|(key, value)| (name == key).then_some(value))
        .unwrap_or_else(|| panic!("missing {name} in {reply}"))
}

fn number(value: &JsonValue, key: &str) -> f64 {
    value.get(key).and_then(JsonValue::as_f64).unwrap()
}

// Read back the actual line including the last glyph. A short string which
// fell off the right edge of the panel must also fail this comparison.
fn panel(app: &App, studio: StudioId, expected: &str) {
    let (y, color) = match studio {
        StudioId::Cad => (314, rgb(142, 222, 168)),
        StudioId::Eda => (324, rgb(186, 212, 232)),
        StudioId::SimAnalysis => (326, rgb(174, 196, 224)),
        _ => unreachable!(),
    };
    let view = ModePanelView {
        active_studio: studio,
        game_visible: false,
        interactive: &app.workspace.interactive,
        is_imported_mesh: false,
        sculpt_stamp_count: 0,
        mode_status: &app.mode_status,
        active_biome_label: "",
        timeline_view: &app.timeline_view,
        timeline_sample: app.timeline_sample,
        proc_graph_blend: 0.0,
        proc_graph_solid: 0.0,
        proc_graph_evals: 0,
        proc_graph_undo_len: 0,
        proc_graph_redo_len: 0,
        imported_geo_overlays: None,
    };
    let mut fb = StudioFramebuffer::new(336, 420);
    render_mode_panel(&mut fb, &view, rgb(120, 200, 230));
    let mut wanted = StudioFramebuffer::new(336, 420);
    let bg = rgb(27, 33, 46);
    wanted.clear(bg);
    assert!(expected.chars().count() <= 44);
    assert!(
        wanted.measure_text_w(expected, 1) <= 278,
        "overwide line {expected}"
    );
    wanted.draw_text(32, y, 1, expected, color);
    let mut ink = 0;
    for row in y..y + 12 {
        let left = row as usize * 336 + 32;
        let span = left..left + 278;
        let reference = &wanted.pixels()[span.clone()];
        ink += reference.iter().filter(|&&p| p != bg).count();
        assert!(
            fb.pixels()[span] == *reference,
            "panel needs {expected:?} at y={row}, status {:?}",
            app.mode_status
        );
    }
    assert!(ink > 0);
}

#[test]
fn parallel_copper_uses_the_whole_net_current_per_segment_and_omissions_are_visible() {
    let files = Files::new();
    let mut app = files.studio(StudioId::Eda);
    app.run_script_text(
        "eda_doc_new sensor 60 40\n\
        eda_doc_add_comp R1 0805 10k 1 2\neda_doc_add_comp R2 0805 22k 1 2\n\
        eda_doc_place R1 15 20 0 top\neda_doc_place R2 40 20 0 top\n\
        eda_doc_add_net MID R1.2 R2.1\neda_doc_add_net LOOP R1.1 R2.2\neda_doc_route",
    )
    .unwrap();
    let board = &mut app.eda_board_doc_mut().unwrap().board;
    let net_id = board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == "MID")
        .unwrap()
        .id;
    board.traces.clear();
    board.vias.clear();
    // Two parallel paths with common endpoints. LOOP is deliberately unrouted.
    for y in [16.0, 24.0] {
        for pair in [[16.0, 20.0], [20.0, y], [34.0, y], [39.0, 20.0]].windows(2) {
            board.traces.push(TraceSegment {
                net_id,
                layer: Layer::TopCopper,
                start: pair[0],
                end: pair[1],
                width_mm: 0.5,
            });
        }
    }
    board.vias.push(Via {
        net_id,
        x_mm: 20.0,
        y_mm: 16.0,
        pad_diameter_mm: 0.9,
        drill_mm: 0.4,
    });
    let args = "R1=0.1:0.6 R2=0.05:0.6 @MID=0.3";
    let reply = query(&mut app, &format!("eda_live_thermal parallel {args}"));
    let checks = files.read("eda/parallel/drc_report.json");
    let hot = files.read("eda/parallel/thermal_hotspots.json");
    let mut sum = 0.0;
    let segments = checks
        .get("trace_ampacity")
        .and_then(JsonValue::as_array)
        .unwrap();
    assert_eq!(segments.len(), 6);
    for segment in segments {
        assert_eq!(number(segment, "current_a"), 0.3);
        sum += 0.09 * number(segment, "resistance_ohm");
    }
    assert!((number(hot.get("power_w").unwrap(), "trace_joule") - sum).abs() < 1e-8);
    let drc = checks.get("drc").unwrap();
    assert_eq!(drc.get("passed").and_then(JsonValue::as_bool), Some(false));
    assert_eq!(field(&reply, "passed"), "false");
    assert_eq!(field(&reply, "source"), "authored_board");
    let revision = app.eda_board_doc().unwrap().revision_sha256().unwrap();
    assert_eq!(field(&reply, "board_sha256"), revision);
    assert_eq!(field(&reply, "drc_passed"), "false");
    assert_eq!(field(&reply, "defaulted_currents"), "1");
    assert_eq!(field(&reply, "via_heat_flow"), "ignored");
    assert_eq!(field(&reply, "current_model"), "full_net_per_segment");
    let model = hot.get("model").unwrap();
    assert_eq!(
        model.get("board_sha256").and_then(JsonValue::as_str),
        Some(revision.as_str())
    );
    assert_eq!(
        model.get("current_model").and_then(JsonValue::as_str),
        Some("full_net_per_segment")
    );
    assert_eq!(
        model
            .get("default_zero_amp_nets")
            .and_then(JsonValue::as_array)
            .unwrap(),
        &[JsonValue::String("LOOP".to_string())]
    );
    assert_eq!(
        model
            .get("via_heat_flow_modelled")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    assert!(app.mode_status.contains("DRC fail"));
    assert!(app.mode_status.ends_with("fail"));
    panel(
        &app,
        StudioId::Eda,
        "PCB 2D C | 0A assumed | no via heat | fail",
    );

    let explicit = query(
        &mut app,
        &format!("eda_live_thermal explicit {args} @LOOP=0"),
    );
    assert_eq!(field(&explicit, "defaulted_currents"), "0");
    assert_eq!(field(&explicit, "power_w"), field(&reply, "power_w"));
    assert_eq!(
        files
            .read("eda/explicit/thermal_hotspots.json")
            .get("model")
            .unwrap()
            .get("default_zero_amp_nets")
            .and_then(JsonValue::as_array)
            .unwrap()
            .len(),
        0
    );
    panel(
        &app,
        StudioId::Eda,
        "PCB 2D C | A/segment | no via heat | fail",
    );
    let before = files.read("eda/parallel/thermal_hotspots.json");
    let err = app
        .run_script_text(&format!("eda_live_thermal parallel {args} @LOOP=-1"))
        .unwrap_err();
    assert!(err.contains("current_a"), "{err}");
    assert_eq!(files.read("eda/parallel/thermal_hotspots.json"), before);
}

#[test]
fn changed_board_cannot_publish_a_finished_temperature_estimate() {
    let files = Files::new();
    let mut app = files.studio(StudioId::Eda);
    app.run_script_text("eda_doc_new_reference\neda_doc_route")
        .unwrap();
    let loads =
        "J1=0.05:8 U1=0.6:1.8 C1=0:1.25 U2=0.02:1.75:5:4 R1=0.01:0.6 D1=0.02:0.8 @VIN_5V=0.3";
    let path = "eda/board/thermal_hotspots.json";
    let first = query(&mut app, &format!("eda_live_thermal board {loads}"));
    let old = files.read(path);
    let index = app.artifact_index().unwrap();
    app.handle_event(HostEvent::ToggleCommandPalette).unwrap();
    app.command_palette.type_text("eda_live_thermal");
    app.command_palette
        .handle_chord(&Chord::parse("Tab").unwrap());
    assert_eq!(
        app.command_palette.argument_entry(),
        Some(("eda_live_thermal", ""))
    );
    let hotter = loads.replace("U1=0.6:", "U1=5.0:");
    app.command_palette.type_text(&format!("board {hotter}"));
    app.handle_event(HostEvent::TextEnter).unwrap();
    let status = &app.mode_status;
    assert!(status.starts_with("Started live run "), "{status}");
    let job = status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let info = app.bg_pool.job_info(job).unwrap();
        if info.completed {
            assert!(info.succeeded, "{info:?}");
            break;
        }
        assert!(Instant::now() < deadline, "{info:?}");
        std::thread::sleep(Duration::from_millis(2));
    }
    app.run_script_text("eda_doc_move U1 26 20").unwrap();
    assert_ne!(
        app.eda_board_doc().unwrap().revision_sha256().unwrap(),
        field(&first, "board_sha256")
    );
    app.step_and_render().unwrap();
    assert!(
        app.mode_status.contains("source changed"),
        "{}",
        app.mode_status
    );
    assert_eq!(app.artifact_index().unwrap(), index);
    assert_eq!(files.read(path), old);
}

#[test]
fn live_beam_numbers_keep_their_base_mesh_and_unverified_factor_even_after_refinement() {
    let files = Files::new();
    let mut app = files.studio(StudioId::SimAnalysis);
    for check in [false, true] {
        let name = if check {
            "second_beam_after_doubling_the_mesh"
        } else {
            "first_beam_without_a_mesh_check"
        };
        let reply = app.run_sim_live_case(name, check).unwrap();
        let report = files.read(&format!("sim/{name}/beam_solution.json"));
        let mesh = report
            .get("mesh_convergence_status")
            .and_then(JsonValue::as_str)
            .unwrap();
        assert_eq!(field(&reply, "result_mesh"), "base");
        assert_eq!(field(&reply, "mesh_convergence_status"), mesh);
        assert_eq!(field(&reply, "stress_verified"), "false");
        assert_eq!(field(&reply, "safety_factor_verified"), "false");
        assert_eq!(
            report
                .get("safety_factor_verified")
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        let peak = field(&reply, "max_stress_mpa").parse::<f64>().unwrap();
        assert!((peak - number(&report, "max_von_mises_pa") / 1.0e6).abs() < 0.001);
        let comparison = match mesh {
            "unchecked" => {
                assert!(!check);
                "no check"
            }
            "converged" => {
                assert!(check);
                "2x agrees"
            }
            "unconverged" => {
                assert!(check);
                "2x differs"
            }
            _ => panic!("{mesh}"),
        };
        assert!(app.mode_status.contains("SF unverified"));
        panel(
            &app,
            StudioId::SimAnalysis,
            &format!("Beam base mm/MPa SF unverified {comparison}"),
        );
    }
}

#[test]
fn long_part_study_names_cannot_hide_the_voxel_warning() {
    assert!(is_occt_available(), "requires the native OCCT library");
    let files = Files::new();
    let mut app = files.studio(StudioId::Cad);
    app.run_script_text("cad_new occt_chamfered_block").unwrap();
    let name = "long_part_name_for_voxel_comparison";
    let reply = query(
        &mut app,
        &format!("cad_live_fem {name} steel fix=z_min z_max=500:0:0 cells=12"),
    );
    let json = files.read(&format!("cad/{name}/{name}.cad_solid_fem.json"));
    let results = json.get("results").unwrap();
    let peak = field(&reply, "approx_peak_mpa").parse::<f64>().unwrap();
    assert!((peak - number(results, "approximate_peak_von_mises_pa") / 1e6).abs() < 0.001);
    assert_eq!(field(&reply, "source"), "open_cad_part");
    assert_eq!(field(&reply, "mesh_kind"), "voxel");
    assert_eq!(field(&reply, "stress_verified"), "false");
    assert!(app.mode_status.contains("voxel"));
    panel(&app, StudioId::Cad, "Part voxel mm | peak MPa estimate");
}
