//! W21-A: the CAD and EDA journeys of a new user, from an empty project to the
//! files a workshop needs.
//!
//! - Part: create, edit, run FEM, undo, export STEP.
//! - Board: create, route, run thermal, export Gerber.
//!
//! One test uses the window alone: key presses, typed text and clicks on drawn
//! buttons, sent through the window's own translation and event entry. The other
//! drives the real `broadsword-studio --agent --mcp` process. The Rust API is
//! used only to read results back.
//!
//! The agent part journey ends at the undo, because no verb exports the open
//! part as STEP. Only the window can do that.
//!
//! These tests need the native OCCT library. Without it they fail instead of
//! passing unchecked.

use crate::scratch;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, parse_json, to_json_canonical};
use brep_kernel::occt_native::OcctShape;
use desktop_studio::DesktopStudioApp;
use desktop_studio::agent_studio_tools::{TOOL_OPEN_PROJECT, TOOL_RUN_VERB, TOOL_SAVE_PROJECT};
use desktop_studio::cad_workspace::is_occt_available;
use desktop_studio::eda_board_doc::{FAB_BUNDLE_GBL, FAB_BUNDLE_GTL, verify_fab_bundle};
use desktop_studio::modes_ui::{RUN_ON_DOCUMENT_BTN, UiRect, document_buttons};
use desktop_studio::path_requests::{AuthoringPathKind, PathKind, PathRequestKind};
use desktop_studio::studio_shell::StudioId;
use desktop_studio::viewport::{STUDIO_ORDER, tab_rect};
use desktop_studio::win32_host::{HostEvent, HostKey, translate_key_down};
use eda_pcb::{GerberPrimitive, parse_gerber_rs274x};
use window_input::latency::FakeClock;

const VK_BACKSPACE: usize = 0x08;
const VK_ENTER: usize = 0x0D;
const VK_F9: usize = 0x78;

/// Held at the bottom, pushed sideways at the top.
const FEM_ARGS: &str = "steel fix=z_min z_max=500:0:0 cells=10";
const AMBIENT_C: f64 = 25.0;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            "forge journey cad eda",
        ))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[track_caller]
fn json_file(path: &Path) -> JsonValue {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    parse_json(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[track_caller]
fn number(json: &JsonValue, path: &[&str]) -> f64 {
    let value = path.iter().fold(json, |value, key| {
        value
            .get(key)
            .unwrap_or_else(|| panic!("no {path:?} in {json:?}"))
    });
    match value {
        JsonValue::Float(v) => *v,
        JsonValue::Int(v) => *v as f64,
        other => panic!("{path:?} is {other:?}"),
    }
}

/// The value of `key` in a `key=value` reply split by `;` or spaces.
#[track_caller]
fn field<'a>(reply: &'a str, key: &str) -> &'a str {
    reply
        .split([';', ' '])
        .find_map(|pair| pair.split_once('=').filter(|(k, _)| *k == key))
        .unwrap_or_else(|| panic!("no {key} in {reply}"))
        .1
}

#[track_caller]
fn assert_close(actual: f64, expected: f64, relative: f64) {
    assert!(
        (actual - expected).abs() <= relative * expected.abs(),
        "got {actual}, want {expected}"
    );
}

/// Checks the exported package and returns the traces drawn on both copper layers.
#[track_caller]
fn check_gerbers(dir: &Path, board: &str, parts: usize) -> usize {
    let checked = verify_fab_bundle(dir).expect("the exported Gerber files are valid");
    assert_eq!(checked.board_name, board);
    assert_eq!(checked.drc_violations, 0);
    assert_eq!(checked.fab_report.bom_rows, parts);
    [FAB_BUNDLE_GTL, FAB_BUNDLE_GBL]
        .iter()
        .map(|name| {
            let text = fs::read_to_string(dir.join(name)).unwrap();
            let gerber = parse_gerber_rs274x(&text).unwrap();
            gerber
                .primitives
                .iter()
                .filter(|p| matches!(p, GerberPrimitive::Draw { .. }))
                .count()
        })
        .sum()
}

/// The app behind the key translation and event entry the window uses.
struct Window {
    app: DesktopStudioApp,
    clock: FakeClock,
}

impl Window {
    fn new() -> Self {
        Self {
            app: DesktopStudioApp::new_cpu_preview(),
            clock: FakeClock::new(1_000),
        }
    }

    #[track_caller]
    fn send(&mut self, ev: HostEvent) {
        assert!(
            self.app.handle_window_event(ev, &self.clock).0,
            "{ev:?} closed the window"
        );
    }

    #[track_caller]
    fn press(&mut self, vk: usize, ctrl: bool, shift: bool) {
        let captured = self.app.project_prompt().is_some()
            || self.app.command_palette.is_open()
            || self.app.jobs_panel.is_open();
        let key = HostKey {
            vk,
            ctrl,
            shift,
            captured,
            ..HostKey::default()
        };
        self.send(translate_key_down(key).expect("the window sends this key"));
    }

    #[track_caller]
    fn key(&mut self, vk: usize) {
        self.press(vk, false, false);
    }

    #[track_caller]
    fn ctrl(&mut self, letter: char) {
        self.press(letter as usize, true, false);
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.send(HostEvent::TextChar(ch));
        }
    }

    #[track_caller]
    fn click(&mut self, rect: UiRect) {
        self.send(HostEvent::ViewportPointerDown {
            x: rect.x + rect.w / 2,
            y: rect.y + rect.h / 2,
            right_button: false,
            shift: false,
        });
        self.send(HostEvent::ViewportPointerUp);
    }

    #[track_caller]
    fn tab(&mut self, studio: StudioId) {
        let index = STUDIO_ORDER.iter().position(|&s| s == studio).unwrap();
        let (x, y, w, h) = tab_rect(index);
        self.send(HostEvent::Click {
            x: x + w / 2,
            y: y + h / 2,
        });
        assert_eq!(self.app.active_studio, studio);
    }

    /// Clicks the button drawn with `label` in the current studio.
    #[track_caller]
    fn button(&mut self, label: &str) {
        let studio = self.app.active_studio;
        let button = document_buttons(studio)
            .iter()
            .find(|button| button.label == label)
            .unwrap_or_else(|| panic!("{studio:?} has no {label} button"));
        self.click(button.rect);
    }

    /// Replaces the text of the open path prompt and presses Enter.
    #[track_caller]
    fn enter_path(&mut self, kind: impl Into<PathKind>, path: &Path) {
        assert_eq!(
            self.app.path_requests.path_kind(),
            Some(kind.into()),
            "{}",
            self.app.mode_status
        );
        let typed = self.app.path_requests.text().unwrap().chars().count();
        for _ in 0..typed {
            self.key(VK_BACKSPACE);
        }
        self.type_text(path.to_str().unwrap());
        self.key(VK_ENTER);
        assert!(
            self.app.project_prompt().is_none(),
            "{:?}",
            self.app.path_requests.error()
        );
    }

    /// Runs the command the palette suggests with `args` typed over its own.
    #[track_caller]
    fn accept(&mut self, verb: &str, args: &str) {
        let entry = self.app.command_palette.argument_entry();
        let (open, suggested) = entry.unwrap_or_else(|| panic!("{}", self.app.mode_status));
        assert_eq!(open, verb);
        for _ in 0..suggested.chars().count() {
            self.key(VK_BACKSPACE);
        }
        self.type_text(args);
        self.key(VK_ENTER);
        assert!(
            !self.app.command_palette.is_open(),
            "{verb} {args}: {}",
            self.app.mode_status
        );
    }

    #[track_caller]
    fn status(&self, part: &str) {
        let status = &self.app.mode_status;
        assert!(status.contains(part), "expected '{part}' in '{status}'");
    }

    /// Runs the studio's live verb from the jobs panel, and draws frames until
    /// its files are in the project.
    #[track_caller]
    fn run_on_document(&mut self, verb: &str, args: &str) {
        let files = |window: &Self| window.app.artifact_index().unwrap().len();
        let before = files(self);
        self.key(VK_F9);
        assert!(self.app.jobs_panel.is_open());
        self.click(RUN_ON_DOCUMENT_BTN);
        self.accept(verb, args);
        self.status("Started live run");
        let deadline = Instant::now() + Duration::from_secs(120);
        while files(self) == before {
            let status = &self.app.mode_status;
            assert!(!status.contains("failed"), "{status}");
            assert!(Instant::now() < deadline, "{verb} never finished: {status}");
            self.app.step_and_render().unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[track_caller]
    fn height(&self) -> f64 {
        let dimensions = self.app.cad_part_dimensions().unwrap();
        dimensions.iter().find(|d| d.key == "h").unwrap().value_mm
    }

    #[track_caller]
    fn volume(&self) -> f64 {
        let part = self.app.cad_workspace().expect("open part");
        part.mass_properties().unwrap().volume_mm3
    }

    #[track_caller]
    fn board_revision(&self) -> String {
        let board = self.app.eda_board_doc().expect("open board");
        board.revision_sha256().unwrap()
    }

    fn traces(&self) -> usize {
        self.app.eda_board_doc().unwrap().board.traces.len()
    }
}

#[test]
fn a_new_user_makes_a_part_and_a_board_in_the_window() {
    assert!(is_occt_available(), "this test needs the OCCT library");
    let dir = Dir::new();
    let project = dir.file("demo.bssession");
    let live = dir.file("demo_artifacts/live");
    let mut window = Window::new();
    window.tab(StudioId::Cad);
    window.press('S' as usize, true, true);
    window.enter_path(PathRequestKind::ProjectSaveAs, &project);

    // Create a part and study it.
    window.button("NEW PART");
    window.accept("cad_new", "occt_chamfered_block");
    let (height, volume) = (window.height(), window.volume());
    // The report must describe the part as it was when the study ran.
    let study = |window: &mut Window, name: &str| {
        window.run_on_document("cad_live_fem", &format!("{name} {FEM_ARGS}"));
        window.status(&format!("approximate FEM {name}: "));
        let report = json_file(&live.join(format!("cad/{name}/{name}.cad_solid_fem.json")));
        assert_close(
            number(&report, &["cad", "exact_volume_mm3"]),
            window.volume(),
            1e-9,
        );
        number(&report, &["results", "max_displacement_m"])
    };
    let short_bend = study(&mut window, "short");
    assert!(short_bend > 0.0);

    // Edit it and run FEM again. The same push bends a taller block further.
    window.button("EDIT DIM");
    window.accept("cad_edit", &format!("h {}", 2.0 * height));
    assert_eq!(window.height(), 2.0 * height);
    assert!(window.volume() > 1.5 * volume);
    let tall_bend = study(&mut window, "tall");
    assert!(
        tall_bend > 1.5 * short_bend,
        "{short_bend} then {tall_bend}"
    );

    // Undo takes back the edit, not the results.
    window.ctrl('Z');
    assert_eq!(window.height(), height);
    assert_close(window.volume(), volume, 1e-9);
    assert_eq!(window.app.artifact_index().unwrap().len(), 4);
    assert_close(study(&mut window, "undone"), short_bend, 1e-9);

    // The STEP file holds the part after the undo.
    let step = dir.file("block.step");
    window.button("SAVE PART AS STEP");
    window.enter_path(AuthoringPathKind::ExportCadPartStep, &step);
    window.status("STEP occt_chamfered_block");
    let solid = OcctShape::from_step_file(&step, true).expect("a closed solid");
    assert_close(
        solid.shape.mass_properties().unwrap().volume_mm3,
        volume,
        1e-6,
    );

    // Create a board in the same project.
    window.tab(StudioId::Eda);
    window.button("NEW BOARD");
    window.accept("eda_doc_new", "sensor 60 40");
    for (part, place) in [
        ("R1 0805 10k 1 2", "R1 15 20 0 top"),
        ("R2 0805 22k 1 2", "R2 40 20 0 top"),
    ] {
        window.button("ADD PART");
        window.accept("eda_doc_add_comp", part);
        window.button("PLACE");
        window.accept("eda_doc_place", place);
    }
    for net in ["MID R1.2 R2.1", "LOOP R1.1 R2.2"] {
        window.button("ADD NET");
        window.accept("eda_doc_add_net", net);
    }

    // Route it.
    assert_eq!(window.traces(), 0);
    window.button("ROUTE");
    window.status("Routed 2/2");
    window.button("BOARD DRC");
    window.status("DRC PASS");
    let traces = window.traces();
    assert!(traces > 0);
    let routed = window.board_revision();

    // Run thermal. More power makes the board hotter, up to a failed check.
    let heat = |window: &mut Window, name: &str, watts: f64, verdict: &str| {
        let args = format!("{name} R1={watts}:0.6 R2=0.05:0.6 @MID=0.1 @LOOP=0.1");
        window.run_on_document("eda_live_thermal", &args);
        window.status(&format!("Live EDA thermal {name}: "));
        assert!(
            window.app.mode_status.ends_with(verdict),
            "{}",
            window.app.mode_status
        );
        let report = json_file(&live.join(format!("eda/{name}/thermal_hotspots.json")));
        assert_close(
            number(&report, &["power_w", "components"]),
            watts + 0.05,
            1e-6,
        );
        // R1 makes the heat, so the hot spot is on its side of the board.
        let spot = report.get("field_c").unwrap().get("hotspot_mm").unwrap();
        let x = match spot.as_array().unwrap()[0] {
            JsonValue::Float(x) => x,
            JsonValue::Int(x) => x as f64,
            ref other => panic!("{other:?}"),
        };
        assert!((x - 15.0).abs() < 5.0, "hot spot at x = {x}");
        number(&report, &["field_c", "max"])
    };
    let warm = heat(&mut window, "warm", 0.2, "pass");
    let hot = heat(&mut window, "hot", 20.0, "fail");
    assert!(AMBIENT_C < warm && warm < hot, "{warm} then {hot}");
    assert_eq!(window.board_revision(), routed, "a study is not an edit");

    // Undo in EDA takes back the route and leaves the part alone.
    window.ctrl('Z');
    assert_eq!(window.traces(), 0);
    assert_eq!(window.height(), height);
    window.ctrl('Y');
    assert_eq!(window.board_revision(), routed);

    // Export Gerber.
    let fab = dir.file("fab");
    window.button("GERBER");
    window.enter_path(AuthoringPathKind::ExportEdaGerber, &fab);
    window.status("Exported Gerber files");
    assert_eq!(check_gerbers(&fab, "sensor", 2), traces);

    // Ctrl+S belongs to the board in EDA, so the project is saved from CAD.
    window.tab(StudioId::Cad);
    window.ctrl('S');
    assert!(!window.app.project_is_dirty(), "{}", window.app.mode_status);

    // The next day everything is still there.
    let mut next = Window::new();
    next.tab(StudioId::Cad);
    next.ctrl('O');
    next.enter_path(PathRequestKind::ProjectOpen, &project);
    assert_eq!(next.height(), height);
    assert_eq!(next.board_revision(), routed);
    let artifacts = next.app.check_project_artifacts().unwrap();
    assert!(artifacts.is_clean(), "{artifacts}");
    assert_eq!(
        next.app.artifact_index().unwrap().len(),
        window.app.artifact_index().unwrap().len()
    );
}

/// Runs one agent process over `calls` and returns the structured result of each.
fn agent(out: &Path, calls: &[(&str, JsonValue)]) -> Vec<JsonValue> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_broadsword-studio"))
        .args(["--agent", "--mcp", "--grant", "scene_mutate", "--out"])
        .arg(out)
        .current_dir(out.parent().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start broadsword-studio");
    let text = |s: &str| JsonValue::String(s.into());
    let request = |id: Option<usize>, method: &str, params: JsonValue| {
        let mut fields = vec![
            ("jsonrpc", text("2.0")),
            ("method", text(method)),
            ("params", params),
        ];
        fields.extend(id.map(|id| ("id", JsonValue::Int(id as i64))));
        to_json_canonical(&json_obj(fields)).unwrap()
    };
    let version = json_obj(vec![("protocolVersion", text("2025-06-18"))]);
    let mut lines = vec![
        request(Some(0), "initialize", version),
        request(None, "notifications/initialized", json_obj(vec![])),
    ];
    lines.extend(calls.iter().enumerate().map(|(i, (tool, arguments))| {
        let params = json_obj(vec![("name", text(tool)), ("arguments", arguments.clone())]);
        request(Some(i + 1), "tools/call", params)
    }));
    let mut stdin = child.stdin.take().unwrap();
    for line in lines {
        writeln!(stdin, "{line}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let replies: Vec<JsonValue> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| parse_json(line).unwrap())
        .collect();
    assert_eq!(replies.len(), calls.len() + 1);
    calls
        .iter()
        .zip(&replies[1..])
        .enumerate()
        .map(|(i, (call, reply))| {
            assert_eq!(
                reply.get("id").and_then(JsonValue::as_i64),
                Some(i as i64 + 1)
            );
            let result = reply.get("result");
            let failed = result
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool);
            assert_eq!(failed, Some(false), "{call:?}: {reply:?}");
            result.unwrap().get("structuredContent").unwrap().clone()
        })
        .collect()
}

/// A `run_verb` call for a script line without quotes.
fn verb(line: &str) -> (&'static str, JsonValue) {
    let mut words = line
        .split_whitespace()
        .map(|word| JsonValue::String(word.into()));
    let name = words.next().unwrap();
    let args = JsonValue::Array(words.collect());
    (
        TOOL_RUN_VERB,
        json_obj(vec![("verb", name), ("args", args)]),
    )
}

fn project(tool: &'static str, path: &str) -> (&'static str, JsonValue) {
    let path = JsonValue::String(path.into());
    (tool, json_obj(vec![("path", path)]))
}

#[track_caller]
fn reply(result: &JsonValue) -> &str {
    result
        .get("replies")
        .and_then(JsonValue::as_array)
        .and_then(|replies| replies.first())
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("no reply in {result:?}"))
}

#[test]
fn an_agent_makes_a_part_and_a_board_over_mcp() {
    assert!(is_occt_available(), "this test needs the OCCT library");
    let dir = Dir::new();
    let out = dir.file("out");
    let calls = [
        project(TOOL_SAVE_PROJECT, "agent"),
        // Create, edit, run FEM, undo.
        verb("cad_new occt_chamfered_block"),
        verb("cad_dimensions"),
        verb(&format!("cad_live_fem short {FEM_ARGS}")),
        verb("cad_edit h 280"),
        verb("cad_dimensions"),
        verb(&format!("cad_live_fem tall {FEM_ARGS}")),
        verb("cad_undo"),
        verb("cad_dimensions"),
        // Create, route, run thermal, export Gerber.
        verb("switch_mode eda"),
        verb("eda_doc_new sensor 60 40"),
        verb("eda_doc_add_comp R1 0805 10k 1 2"),
        verb("eda_doc_add_comp R2 0805 22k 1 2"),
        verb("eda_doc_add_net MID R1.2 R2.1"),
        verb("eda_doc_add_net LOOP R1.1 R2.2"),
        verb("eda_doc_place R1 15 20 0 top"),
        verb("eda_doc_place R2 40 20 0 top"),
        verb("eda_doc_route"),
        verb("eda_doc_drc"),
        verb("eda_live_thermal board R1=0.2:0.6 R2=0.05:0.6 @MID=0.1 @LOOP=0.1"),
        verb("eda_doc_export fab"),
        verb("query eda_doc"),
        verb("query artifacts"),
        (TOOL_SAVE_PROJECT, json_obj(vec![])),
    ];
    let results = agent(&out, &calls);
    // The reply to the `nth` call of the verb line `line`.
    let said = |line: &str, nth: usize| {
        let wanted = verb(line);
        let at = calls
            .iter()
            .enumerate()
            .filter(|(_, call)| **call == wanted)
            .nth(nth)
            .unwrap_or_else(|| panic!("{line} was not called"))
            .0;
        reply(&results[at])
    };
    let value = |text: &str, key: &str| field(text, key).parse::<f64>().unwrap();

    let first = said("cad_dimensions", 0);
    assert!(value(first, "h") < 150.0, "{first}");
    assert_eq!(value(said("cad_dimensions", 1), "h"), 280.0);
    assert_eq!(said("cad_dimensions", 2), first, "undo restores the part");
    let bend = |name: &str| {
        let study = said(&format!("cad_live_fem {name} {FEM_ARGS}"), 0);
        value(study, "max_displacement_mm")
    };
    assert!(bend("short") > 0.0 && bend("tall") > 1.5 * bend("short"));

    let thermal = said(
        "eda_live_thermal board R1=0.2:0.6 R2=0.05:0.6 @MID=0.1 @LOOP=0.1",
        0,
    );
    assert_eq!(field(thermal, "passed"), "true");
    assert!(value(thermal, "max_c") > AMBIENT_C, "{thermal}");
    let board = said("query eda_doc", 0);
    let traces = value(board, "traces") as usize;
    assert!(traces > 0, "{board}");
    assert_eq!(field(board, "drc"), "0");
    assert_eq!(check_gerbers(&out.join("fab"), "sensor", 2), traces);
    let artifacts = said("query artifacts", 0);
    assert_eq!(field(artifacts, "bad"), "0");

    // A second process finds the same part, board and results.
    let reopened = agent(
        &out,
        &[
            project(TOOL_OPEN_PROJECT, "agent.bssession"),
            verb("cad_dimensions"),
            verb("query artifacts"),
            verb("switch_mode eda"),
            verb("query eda_doc"),
        ],
    );
    assert_eq!(reply(&reopened[1]), first);
    assert_eq!(reply(&reopened[2]), artifacts);
    assert_eq!(field(reply(&reopened[4]), "sha256"), field(board, "sha256"));
}
