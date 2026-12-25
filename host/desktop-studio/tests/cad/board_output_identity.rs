//! The exported board must retain the edited pins, copper and loads. All pad
//! drawings here are synthetic and do not qualify any named footprint.

use crate::scratch;

use std::{
    fs,
    path::{Path, PathBuf},
};

use desktop_studio::{
    DesktopStudioApp as App,
    eda_board_doc::{EdaBoardDocument as Board, verify_fab_bundle},
    path_requests::AuthoringPathKind as Action,
    studio_shell::StudioId,
};

use eda_pcb::{
    DrcViolationKind, DrillHit, FootprintPlacement,
    GerberPrimitive::{Draw, Flash},
    Layer::{BottomCopper, TopCopper},
    MountingHole, PadDef, PadLayers, PadShape, PinDirection, PinRef, SchematicComponent,
    SchematicNet, SchematicPin, TraceSegment, Via, parse_excellon, parse_gerber_rs274x,
};
use foundation::json::{JsonValue, parse_json};

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "pcb-output",
        ))
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(app: &mut App, action: Action, path: &Path) -> Result<(), String> {
    app.open_path_request(action, path.display().to_string());
    app.submit_path_request().map(|_| ())
}

#[test]
fn export_rejects_a_swapped_pin_index_until_explicit_resynchronization() {
    let files = Files::new();
    let mut doc = Board::reference_regulator_sensor_board().unwrap();
    doc.route().unwrap();
    let good = doc.run_drc().unwrap();
    assert!(good.passed);
    let expected = doc.board.netlist.clone();
    let [a, b] = [&expected.nets[0], &expected.nets[1]];
    doc.board.netlist.pin_to_net.insert(a.pins[0].clone(), b.id);
    doc.board.netlist.pin_to_net.insert(b.pins[0].clone(), a.id);
    let swapped = doc.board.clone();

    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    app.set_eda_board_doc(Some(doc.clone()));
    let dest = files.0.join("unpublished");
    let selection = app.workspace.context.selected_uri.clone();
    let err = request(&mut app, Action::ExportEdaGerber, &dest).unwrap_err();
    assert!(err.contains("out of sync"), "{err}");
    assert!(!dest.exists());
    assert_eq!(app.workspace.context.selected_uri, selection);
    let live = app.eda_board_doc().unwrap();
    assert_eq!(live.board, swapped);
    assert_eq!(live.last_drc_report.as_ref(), Some(&good));

    let err = doc.validate_for_fab().unwrap_err();
    assert!(err.contains("out of sync"), "{err}");
    assert_eq!(doc.board, swapped);
    assert_eq!(doc.last_erc_passed, Some(true));
    assert!(doc.last_drc_report.is_none());

    let mut by_drc = doc.clone();
    assert_eq!(by_drc.run_drc().unwrap(), good);
    assert_eq!(by_drc.board.netlist, expected);
    assert_eq!(doc.compile_netlist().unwrap(), expected);
    assert_eq!(doc.validate_for_fab().unwrap(), good);
    doc.export_fab_bundle(&dest).unwrap();
    assert!(dest.join("board.bspcb2").is_file());
}

fn studio() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    app
}

// Two parallel 36 mm rails. FEED changes layers 13 mm from the left
// terminal. RETURN uses a plated component hole and a wider bottom trace.
// Reuse labels understood by the illustrative generator but supply all pads.
fn explicit() -> Board {
    let mut doc = Board::new("rails", 60., 40.).unwrap();
    for (refdes, footprint) in [("J1", "0603"), ("U2", "1206")] {
        doc.add_component(SchematicComponent {
            refdes: refdes.into(),
            footprint: footprint.into(),
            value: "synthetic".into(),
            pins: ["1", "2"]
                .map(|name| SchematicPin {
                    name: name.into(),
                    direction: PinDirection::Passive,
                })
                .into(),
        })
        .unwrap();
    }
    for (name, pin) in [("FEED", "1"), ("RETURN", "2")] {
        doc.add_net(SchematicNet {
            name: name.into(),
            pins: vec![PinRef::new("J1", pin), PinRef::new("U2", pin)],
        })
        .unwrap();
    }
    let pad = |pin: &str, rel_x_mm, shape, layers, drill_mm| PadDef {
        pin: pin.into(),
        rel_x_mm,
        rel_y_mm: 0.,
        shape,
        layers,
        drill_mm,
    };
    doc.add_placement(FootprintPlacement {
        refdes: "J1".into(),
        x_mm: 12.,
        y_mm: 20.,
        side: TopCopper,
        rotation_deg: 90.,
        pads: vec![
            pad(
                "1",
                -4.,
                PadShape::Rect {
                    width_mm: 1.,
                    height_mm: 2.,
                },
                PadLayers::TopOnly,
                None,
            ),
            pad(
                "2",
                4.,
                PadShape::Circle { diameter_mm: 1.8 },
                PadLayers::ThroughHole,
                Some(0.8),
            ),
        ],
    })
    .unwrap();
    doc.add_placement(FootprintPlacement {
        refdes: "U2".into(),
        x_mm: 48.,
        y_mm: 20.,
        side: BottomCopper,
        rotation_deg: 270.,
        pads: vec![
            pad(
                "1",
                4.,
                PadShape::Oblong {
                    width_mm: 1.2,
                    height_mm: 2.4,
                },
                PadLayers::BottomOnly,
                None,
            ),
            pad(
                "2",
                -4.,
                PadShape::Rect {
                    width_mm: 1.8,
                    height_mm: 1.4,
                },
                PadLayers::BottomOnly,
                None,
            ),
        ],
    })
    .unwrap();
    doc.add_mounting_hole(MountingHole {
        x_mm: 5.,
        y_mm: 5.,
        drill_mm: 2.6,
    })
    .unwrap();
    let nets = doc.compile_netlist().unwrap();
    let feed = nets.pin_to_net[&PinRef::new("J1", "1")];
    let ret = nets.pin_to_net[&PinRef::new("J1", "2")];
    doc.board.vias.push(Via {
        net_id: feed,
        x_mm: 25.,
        y_mm: 16.,
        pad_diameter_mm: 1.,
        drill_mm: 0.4,
    });
    doc.board.traces = vec![
        TraceSegment {
            net_id: feed,
            layer: TopCopper,
            start: [12., 16.],
            end: [25., 16.],
            width_mm: 0.4,
        },
        TraceSegment {
            net_id: feed,
            layer: BottomCopper,
            start: [25., 16.],
            end: [48., 16.],
            width_mm: 0.4,
        },
        TraceSegment {
            net_id: ret,
            layer: BottomCopper,
            start: [12., 24.],
            end: [48., 24.],
            width_mm: 0.8,
        },
    ];
    doc
}

fn reopen(dir: &Path) -> App {
    let doc = explicit();
    let bytes = doc.encode_bspcb2().unwrap();
    let file = dir.join("two rails.bspcb2");
    let mut writer = studio();
    writer.set_eda_board_doc(Some(doc.clone()));
    request(&mut writer, Action::SaveEdaBoard, &file).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), bytes);
    drop(writer);

    let mut reader = studio();
    request(&mut reader, Action::OpenEdaBoard, &file).unwrap();
    let loaded = reader.eda_board_doc().unwrap();
    assert_eq!(loaded.board, doc.board);
    assert_eq!(loaded.schematic, doc.schematic);
    assert_eq!(loaded.encode_bspcb2().unwrap(), bytes);
    reader
}

#[test]
fn illustrative_named_sizes_do_not_describe_the_explicit_drawing() {
    let mut app = studio();
    app.run_script_text("eda_doc_new defaults 60 40").unwrap();
    for (id, label, x) in [
        ("R1", "0603", 10),
        ("R2", "0805", 20),
        ("R3", "1206", 30),
        ("R4", "SMD2", 40),
    ] {
        app.run_script_text(&format!(
            "eda_doc_add_comp {id} {label} sample 1 2\neda_doc_place {id} {x} 20 270 bottom"
        ))
        .unwrap();
        let doc = app.eda_board_doc().unwrap();
        assert_eq!(doc.component(id).unwrap().footprint, label);
        let pads = &doc.placement(id).unwrap().pads;
        assert_eq!(pads.len(), 2);
        for (pad, (pin, x)) in pads.iter().zip([("1", -1.5), ("2", 1.5)]) {
            assert_eq!(pad.pin, pin);
            assert_eq!([pad.rel_x_mm, pad.rel_y_mm], [x, 0.]);
            assert_eq!(pad.layers, PadLayers::BottomOnly);
            assert_eq!(
                pad.shape,
                PadShape::Rect {
                    width_mm: 1.2,
                    height_mm: 1.3
                }
            );
        }
    }
    let generated = app.eda_board_doc().unwrap().placement("R3").unwrap();
    assert_ne!(generated.pads, explicit().placement("U2").unwrap().pads);
}

#[test]
fn opened_explicit_pads_and_net_ids_drive_the_registered_layers_and_drills() {
    let files = Files::new();
    let mut app = reopen(&files.0);
    let dest = files.0.join("output layers");
    request(&mut app, Action::ExportEdaGerber, &dest).unwrap();
    let check = verify_fab_bundle(&dest).unwrap();
    assert_eq!(check.board_name, "rails");
    assert_eq!(check.drc_violations, 0);
    assert_eq!(
        fs::read(dest.join("board.bspcb2")).unwrap(),
        fs::read(files.0.join("two rails.bspcb2")).unwrap()
    );
    let doc = app.eda_board_doc().unwrap();
    let drc = doc.last_drc_report.as_ref().unwrap();
    assert!(drc.passed && drc.violations.is_empty());
    assert_eq!((drc.routed_nets, drc.total_nets), (2, 2));
    for (net, pin) in [("FEED", "1"), ("RETURN", "2")] {
        let terminals = [PinRef::new("J1", pin), PinRef::new("U2", pin)];
        let owner = doc
            .board
            .netlist
            .nets
            .iter()
            .find(|n| n.name == net)
            .unwrap();
        assert_eq!(owner.pins, terminals);
        for point in terminals {
            assert_eq!(doc.board.netlist.pin_to_net[&point], owner.id);
        }
    }

    let read = |name: &str| {
        let bytes = fs::read(dest.join(name)).unwrap();
        let uri = format!("eda://boards/rails/{name}");
        let record = app.workspace.context.doc.db.get_by_uri(&uri).unwrap();
        assert_eq!(record.payload.as_slice(), bytes.as_slice());
        String::from_utf8(bytes).unwrap()
    };
    let via = Flash {
        center: [25., 16.],
        shape: PadShape::Circle { diameter_mm: 1. },
    };
    let hole = Flash {
        center: [12., 24.],
        shape: PadShape::Circle { diameter_mm: 1.8 },
    };
    let top = parse_gerber_rs274x(&read("top_copper.gtl")).unwrap();
    let bottom = parse_gerber_rs274x(&read("bottom_copper.gbl")).unwrap();
    assert!(top.unit_mm && bottom.unit_mm);
    assert!(top.regions.is_empty() && bottom.regions.is_empty());
    assert_eq!(
        top.primitives,
        [
            Draw {
                start: [12., 16.],
                end: [25., 16.],
                width_mm: 0.4
            },
            Flash {
                center: [12., 16.],
                shape: PadShape::Rect {
                    width_mm: 2.,
                    height_mm: 1.
                }
            },
            hole.clone(),
            via.clone(),
        ]
    );
    assert_eq!(
        bottom.primitives,
        [
            Draw {
                start: [25., 16.],
                end: [48., 16.],
                width_mm: 0.4
            },
            Draw {
                start: [12., 24.],
                end: [48., 24.],
                width_mm: 0.8
            },
            hole,
            Flash {
                center: [48., 16.],
                shape: PadShape::Oblong {
                    width_mm: 2.4,
                    height_mm: 1.2
                }
            },
            Flash {
                center: [48., 24.],
                shape: PadShape::Rect {
                    width_mm: 1.4,
                    height_mm: 1.8
                }
            },
            via,
        ]
    );
    let plated = parse_excellon(&read("drills_pth.drl")).unwrap();
    let mounting = parse_excellon(&read("drills_npth.drl")).unwrap();
    assert!(plated.unit_mm && mounting.unit_mm);
    assert_eq!(
        plated.hits,
        [
            DrillHit {
                x_mm: 25.,
                y_mm: 16.,
                diameter_mm: 0.4
            },
            DrillHit {
                x_mm: 12.,
                y_mm: 24.,
                diameter_mm: 0.8
            },
        ]
    );
    assert_eq!(
        mounting.hits,
        [DrillHit {
            x_mm: 5.,
            y_mm: 5.,
            diameter_mm: 2.6
        }]
    );
}

#[test]
fn consistent_schematic_pin_swap_leaves_the_copper_wrong() {
    let mut doc = explicit();
    let before = doc.board.traces.clone();
    doc.schematic.nets[0].pins[1] = PinRef::new("U2", "2");
    doc.schematic.nets[1].pins[1] = PinRef::new("U2", "1");
    doc.compile_netlist().unwrap();
    let files = Files::new();
    let dest = files.0.join("wrong");
    let reason = doc.export_fab_bundle(&dest).unwrap_err();
    assert!(reason.contains("DRC"), "{reason}");
    assert!(!dest.exists());
    assert_eq!(doc.board.traces, before);
    let drc = doc.last_drc_report.unwrap();
    assert_eq!(drc.routed_nets, 0);
    for kind in [
        DrcViolationKind::UnroutedNet,
        DrcViolationKind::ShortCircuit,
    ] {
        assert!(drc.violations.iter().any(|v| v.kind == kind), "{drc:?}");
    }
}

fn number(obj: &JsonValue, key: &str) -> f64 {
    obj.get(key)
        .and_then(JsonValue::as_f64)
        .unwrap_or_else(|| panic!("missing {key} in {obj:?}"))
}

#[track_caller]
fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-10,
        "got {actual}, expected {expected}"
    );
}

#[test]
fn same_saved_copper_distinguishes_current_from_component_heating() {
    let files = Files::new();
    let mut app = reopen(&files.0);
    app.save_project_as(&files.0.join("study.bssession"))
        .unwrap();
    let board = app.eda_board_doc().unwrap().clone();
    let revision = board.revision_sha256().unwrap();
    let root = files.0.join("study_artifacts/live/eda");
    let run = |app: &mut App, name: &str, left: f64, right: f64, amps: f64| {
        let script = format!(
            "eda_live_thermal {name} J1={left}:1.2:8:3 U2={right}:1.1:8:3 @FEED={amps} @RETURN=0.2"
        );
        app.run_script_text(&script)
            .unwrap_or_else(|e| panic!("{script}: {e}"));
        assert_eq!(app.eda_board_doc(), Some(&board));
        let read = |file: &str| {
            parse_json(&fs::read_to_string(root.join(name).join(file)).unwrap()).unwrap()
        };
        let hot = read("thermal_hotspots.json");
        let model = hot.get("model").unwrap();
        assert_eq!(
            model.get("board_sha256").unwrap().as_str(),
            Some(revision.as_str())
        );
        assert_eq!(
            model.get("current_model").unwrap().as_str(),
            Some("full_net_per_segment")
        );
        assert!(
            model
                .get("default_zero_amp_nets")
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(number(model, "via_count"), 1.);
        assert_eq!(
            model.get("via_heat_flow_modelled").unwrap().as_bool(),
            Some(false)
        );
        assert_eq!(number(model, "ambient_c"), 25.);
        let checks = read("drc_report.json");
        let drc = checks.get("drc").unwrap();
        assert_eq!(drc.get("passed").unwrap().as_bool(), Some(true));
        assert_eq!(number(drc, "routed_nets"), 2.);
        assert_eq!(number(checks.get("rules").unwrap(), "copper_oz"), 1.);
        let segments = checks.get("trace_ampacity").unwrap().as_array().unwrap();
        assert_eq!(segments.len(), 3);
        // Independent resistance from the drawing in SI units. The adapter
        // uses 1.378 mil copper and corrects resistivity from 20 C to 25 C.
        let rho = 1.724e-8 * (1. + 0.00393 * 5.);
        let thickness_m = 1.378 * 25.4e-6;
        let mut total = 0.;
        for (net, side, mm, width, current) in [
            ("FEED", "top", 13., 0.4, amps),
            ("FEED", "bottom", 23., 0.4, amps),
            ("RETURN", "bottom", 36., 0.8, 0.2),
        ] {
            let trace = segments
                .iter()
                .find(|r| {
                    r.get("net").unwrap().as_str() == Some(net)
                        && r.get("layer").unwrap().as_str() == Some(side)
                })
                .unwrap();
            let resistance = rho * mm / (width * thickness_m);
            let heat = current * current * resistance;
            close(number(trace, "current_a"), current);
            close(number(trace, "length_mm"), mm);
            close(number(trace, "width_mm"), width);
            close(number(trace, "resistance_ohm"), resistance);
            close(number(trace, "voltage_drop_v"), current * resistance);
            close(number(trace, "joule_w"), heat);
            total += heat;
        }
        let power = hot.get("power_w").unwrap();
        close(number(power, "components"), left + right);
        close(number(power, "trace_joule"), total);
        close(number(power, "total"), left + right + total);
        assert!(number(power, "energy_balance_rel_error") < 1e-6);
        let field = hot.get("field_c").unwrap();
        let xy = field.get("hotspot_mm").unwrap().as_array().unwrap();
        let x = xy[0].as_f64().unwrap();
        let y = xy[1].as_f64().unwrap();
        let expected_x = if left > right { 12. } else { 48. };
        assert!(
            (x - expected_x).abs() < 4. && (y - 20.).abs() < 5.,
            "{name} at ({x},{y})"
        );
        assert!(number(field, "max") > 25.);
        number(power, "trace_joule")
    };
    let left = run(&mut app, "left", 0.6, 0.02, 0.4);
    let right = run(&mut app, "right", 0.02, 0.6, 0.4);
    close(left, right);
    let higher = run(&mut app, "current", 0.02, 0.6, 1.2);
    assert!(higher > right);

    let prior = root.join("current/thermal_hotspots.json");
    let bytes = fs::read(&prior).unwrap();
    let err = app
        .run_script_text("eda_live_thermal current J1=1:1 @FEED=1.2 @RETURN=0.2")
        .unwrap_err();
    assert!(err.contains("U2"), "{err}");
    assert_eq!(fs::read(prior).unwrap(), bytes);
    assert_eq!(app.eda_board_doc(), Some(&board));
}
