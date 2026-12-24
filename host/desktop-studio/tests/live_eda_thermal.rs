//! W10-A: Live EDA board document (`EdaBoardDocument`) -> thermal bridge adapter tests.

use desktop_studio::eda_board_doc;
use desktop_studio::eda_cad_thermal_bridge;

#[path = "../src/live_adapters/eda_thermal.rs"]
mod eda_thermal;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::AssetDb;
use eda_board_doc::EdaBoardDocument;
use eda_cad_thermal_bridge::{
    ComponentSpec, EdaThermalBridgeSpec, EnclosureSpec, KeepoutSpec, MountingHoleSpec, NetSpec,
    PadSpec, ThermalSpec, TraceSpec, run_eda_cad_thermal_bridge,
};
use eda_pcb::{
    DesignRules, DrcViolationKind, FootprintPlacement, KeepoutZone, Layer, MountingHole, NetId,
    PadDef, PadLayers, PadShape, PinDirection, PinRef, SchematicComponent, SchematicNet,
    SchematicPin, TraceSegment, Via,
};
use eda_thermal::{
    ComponentThermalInput, EdaThermalAdapterConfig, EdaThermalAdapterError,
    eda_thermal_spec_from_document, run_eda_thermal_on_document,
};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Self {
        let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("forge_w10a_eda_thermal_{label}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn rect_pad(pin: &str, rel_x_mm: f64, rel_y_mm: f64, side: Layer) -> PadDef {
    let layers = match side {
        Layer::TopCopper => PadLayers::TopOnly,
        Layer::BottomCopper => PadLayers::BottomOnly,
    };
    PadDef {
        pin: pin.to_string(),
        rel_x_mm,
        rel_y_mm,
        shape: PadShape::Rect {
            width_mm: 1.6,
            height_mm: 1.6,
        },
        drill_mm: None,
        layers,
    }
}

fn push_polyline(
    doc: &mut EdaBoardDocument,
    net_name: &str,
    layer: Layer,
    points: &[[f64; 2]],
    width_mm: f64,
) {
    let net_id = doc
        .board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == net_name)
        .unwrap_or_else(|| panic!("missing net `{net_name}`"))
        .id;
    for seg in points.windows(2) {
        doc.board.traces.push(TraceSegment {
            net_id,
            layer,
            start: seg[0],
            end: seg[1],
            width_mm,
        });
    }
}

/// Builds an `EdaBoardDocument` equivalent to `reference_spec` in
/// `tests/eda_cad_thermal_bridge.rs`: 80x60 mm two-layer regulator board with
/// J1, U1, R1, four corner mounting holes, one keepout, four nets and routed
/// traces.
fn build_reference_regulator_document(name: &str) -> EdaBoardDocument {
    let mut doc = EdaBoardDocument::new(name, 80.0, 60.0).expect("new board document");
    doc.rules.min_clearance_mm = 0.2;
    doc.rules.min_trace_width_mm = 0.25;

    doc.add_component(SchematicComponent {
        refdes: "J1".to_string(),
        footprint: "CONN_3P".to_string(),
        value: "PWR_IN".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "3".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })
    .expect("add J1");

    doc.add_component(SchematicComponent {
        refdes: "U1".to_string(),
        footprint: "SOT-223".to_string(),
        value: "LDO_5V".to_string(),
        pins: vec![
            SchematicPin {
                name: "IN".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "GND".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "OUT".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })
    .expect("add U1");

    doc.add_component(SchematicComponent {
        refdes: "R1".to_string(),
        footprint: "2512".to_string(),
        value: "10R".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })
    .expect("add R1");

    doc.add_net(SchematicNet {
        name: "VIN".to_string(),
        pins: vec![PinRef::new("J1", "1"), PinRef::new("U1", "IN")],
    })
    .expect("add VIN");
    doc.add_net(SchematicNet {
        name: "GND".to_string(),
        pins: vec![PinRef::new("J1", "2"), PinRef::new("U1", "GND")],
    })
    .expect("add GND");
    doc.add_net(SchematicNet {
        name: "VOUT".to_string(),
        pins: vec![PinRef::new("U1", "OUT"), PinRef::new("R1", "1")],
    })
    .expect("add VOUT");
    doc.add_net(SchematicNet {
        name: "RET".to_string(),
        pins: vec![PinRef::new("R1", "2"), PinRef::new("J1", "3")],
    })
    .expect("add RET");

    doc.compile_netlist().expect("compile netlist");

    doc.add_placement(FootprintPlacement {
        refdes: "J1".to_string(),
        x_mm: 8.0,
        y_mm: 30.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            rect_pad("1", 0.0, -4.0, Layer::TopCopper),
            rect_pad("2", 0.0, 0.0, Layer::TopCopper),
            rect_pad("3", 0.0, 4.0, Layer::TopCopper),
        ],
    })
    .expect("place J1");

    doc.add_placement(FootprintPlacement {
        refdes: "U1".to_string(),
        x_mm: 40.0,
        y_mm: 30.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            rect_pad("IN", -6.0, -3.0, Layer::TopCopper),
            rect_pad("GND", -6.0, 3.0, Layer::TopCopper),
            rect_pad("OUT", 6.0, 0.0, Layer::TopCopper),
        ],
    })
    .expect("place U1");

    doc.add_placement(FootprintPlacement {
        refdes: "R1".to_string(),
        x_mm: 64.0,
        y_mm: 30.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            rect_pad("1", -3.5, 0.0, Layer::TopCopper),
            rect_pad("2", 3.5, 0.0, Layer::TopCopper),
        ],
    })
    .expect("place R1");

    for (x_mm, y_mm) in [(5.0, 5.0), (75.0, 5.0), (5.0, 55.0), (75.0, 55.0)] {
        doc.add_mounting_hole(MountingHole {
            x_mm,
            y_mm,
            drill_mm: 3.2,
        })
        .expect("add mounting hole");
    }

    doc.add_keepout(KeepoutZone {
        min_x_mm: 50.0,
        min_y_mm: 8.0,
        max_x_mm: 68.0,
        max_y_mm: 20.0,
        layer: None,
    })
    .expect("add keepout");

    push_polyline(
        &mut doc,
        "VIN",
        Layer::TopCopper,
        &[[8.0, 26.0], [34.0, 27.0]],
        1.0,
    );
    push_polyline(
        &mut doc,
        "GND",
        Layer::TopCopper,
        &[[8.0, 30.0], [30.0, 30.0], [34.0, 33.0]],
        1.0,
    );
    push_polyline(
        &mut doc,
        "VOUT",
        Layer::TopCopper,
        &[[46.0, 30.0], [60.5, 30.0]],
        1.0,
    );
    push_polyline(
        &mut doc,
        "RET",
        Layer::TopCopper,
        &[
            [67.5, 30.0],
            [70.0, 30.0],
            [70.0, 50.0],
            [8.0, 50.0],
            [8.0, 34.0],
        ],
        1.0,
    );

    doc
}

fn reference_adapter_config() -> EdaThermalAdapterConfig {
    EdaThermalAdapterConfig {
        name_override: None,
        board_thickness_mm: 1.6,
        copper_oz: 1.0,
        component_loads: BTreeMap::from([
            (
                "J1".to_string(),
                ComponentThermalInput::with_body_size(0.05, 8.0, 5.0, 12.0),
            ),
            (
                "U1".to_string(),
                ComponentThermalInput::with_body_size(0.5, 3.0, 10.0, 10.0),
            ),
            (
                "R1".to_string(),
                ComponentThermalInput::with_body_size(0.125, 1.0, 6.0, 3.0),
            ),
        ]),
        net_currents_a: BTreeMap::from([
            ("VIN".to_string(), 1.5),
            ("GND".to_string(), 1.5),
            ("VOUT".to_string(), 1.0),
            ("RET".to_string(), 1.0),
        ]),
        enclosure: EnclosureSpec {
            wall_clearance_mm: 2.0,
            top_clearance_mm: 10.0,
            bottom_clearance_mm: 5.0,
            standoff_clearance_mm: 2.5,
        },
        thermal: ThermalSpec {
            ambient_c: 25.0,
            convection_w_m2k: 15.0,
            board_conductivity_w_mk: 0.8,
            mount_conductance_w_k: 0.5,
            max_component_temp_c: 105.0,
            max_trace_rise_c: 20.0,
            grid_nx: 80,
            grid_ny: 60,
        },
    }
}

/// Exact `reference_spec` from `tests/eda_cad_thermal_bridge.rs` for 1-to-1
/// comparison against the adapter output.
fn expected_reference_spec(name: &str) -> EdaThermalBridgeSpec {
    let pad = |pin: &str, rel_x_mm: f64, rel_y_mm: f64| PadSpec {
        pin: pin.to_string(),
        rel_x_mm,
        rel_y_mm,
        width_mm: 1.6,
        height_mm: 1.6,
        drill_mm: None,
        layers: None,
        shape: None,
    };
    EdaThermalBridgeSpec {
        name: name.to_string(),
        board_width_mm: 80.0,
        board_height_mm: 60.0,
        board_thickness_mm: 1.6,
        copper_oz: 1.0,
        clearance_mm: 0.2,
        min_trace_width_mm: 0.25,
        design_rules: Some(DesignRules::fab_ready()),
        mounting_holes: [[5.0, 5.0], [75.0, 5.0], [5.0, 55.0], [75.0, 55.0]]
            .iter()
            .map(|p| MountingHoleSpec {
                x_mm: p[0],
                y_mm: p[1],
                drill_mm: 3.2,
            })
            .collect(),
        keepouts: vec![KeepoutSpec {
            min_x_mm: 50.0,
            min_y_mm: 8.0,
            max_x_mm: 68.0,
            max_y_mm: 20.0,
            layer: None,
        }],
        components: vec![
            ComponentSpec {
                refdes: "J1".to_string(),
                x_mm: 8.0,
                y_mm: 30.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                body_width_mm: 5.0,
                body_depth_mm: 12.0,
                height_mm: 8.0,
                power_w: 0.05,
                pads: vec![pad("1", 0.0, -4.0), pad("2", 0.0, 0.0), pad("3", 0.0, 4.0)],
            },
            ComponentSpec {
                refdes: "U1".to_string(),
                x_mm: 40.0,
                y_mm: 30.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                body_width_mm: 10.0,
                body_depth_mm: 10.0,
                height_mm: 3.0,
                power_w: 0.5,
                pads: vec![
                    pad("IN", -6.0, -3.0),
                    pad("GND", -6.0, 3.0),
                    pad("OUT", 6.0, 0.0),
                ],
            },
            ComponentSpec {
                refdes: "R1".to_string(),
                x_mm: 64.0,
                y_mm: 30.0,
                rotation_deg: 0.0,
                side: Layer::TopCopper,
                body_width_mm: 6.0,
                body_depth_mm: 3.0,
                height_mm: 1.0,
                power_w: 0.125,
                pads: vec![pad("1", -3.5, 0.0), pad("2", 3.5, 0.0)],
            },
        ],
        nets: vec![
            NetSpec {
                name: "VIN".to_string(),
                pins: vec![
                    ("J1".to_string(), "1".to_string()),
                    ("U1".to_string(), "IN".to_string()),
                ],
                current_a: 1.5,
            },
            NetSpec {
                name: "GND".to_string(),
                pins: vec![
                    ("J1".to_string(), "2".to_string()),
                    ("U1".to_string(), "GND".to_string()),
                ],
                current_a: 1.5,
            },
            NetSpec {
                name: "VOUT".to_string(),
                pins: vec![
                    ("U1".to_string(), "OUT".to_string()),
                    ("R1".to_string(), "1".to_string()),
                ],
                current_a: 1.0,
            },
            NetSpec {
                name: "RET".to_string(),
                pins: vec![
                    ("R1".to_string(), "2".to_string()),
                    ("J1".to_string(), "3".to_string()),
                ],
                current_a: 1.0,
            },
        ],
        traces: vec![
            TraceSpec {
                net: "VIN".to_string(),
                layer: Layer::TopCopper,
                points_mm: vec![[8.0, 26.0], [34.0, 27.0]],
                width_mm: 1.0,
            },
            TraceSpec {
                net: "GND".to_string(),
                layer: Layer::TopCopper,
                points_mm: vec![[8.0, 30.0], [30.0, 30.0], [34.0, 33.0]],
                width_mm: 1.0,
            },
            TraceSpec {
                net: "VOUT".to_string(),
                layer: Layer::TopCopper,
                points_mm: vec![[46.0, 30.0], [60.5, 30.0]],
                width_mm: 1.0,
            },
            TraceSpec {
                net: "RET".to_string(),
                layer: Layer::TopCopper,
                points_mm: vec![
                    [67.5, 30.0],
                    [70.0, 30.0],
                    [70.0, 50.0],
                    [8.0, 50.0],
                    [8.0, 34.0],
                ],
                width_mm: 1.0,
            },
        ],
        vias: Vec::new(),
        enclosure: EnclosureSpec {
            wall_clearance_mm: 2.0,
            top_clearance_mm: 10.0,
            bottom_clearance_mm: 5.0,
            standoff_clearance_mm: 2.5,
        },
        thermal: ThermalSpec {
            ambient_c: 25.0,
            convection_w_m2k: 15.0,
            board_conductivity_w_mk: 0.8,
            mount_conductance_w_k: 0.5,
            max_component_temp_c: 105.0,
            max_trace_rise_c: 20.0,
            grid_nx: 80,
            grid_ny: 60,
        },
    }
}

#[test]
fn reference_regulator_document_maps_faithfully_and_runs_deterministically() {
    let mut doc = build_reference_regulator_document("power_board");
    let config = reference_adapter_config();

    let mapped = eda_thermal_spec_from_document(&doc, &config).expect("map reference board");
    let mut loads = config.clone();
    loads.net_currents_a.clear();
    assert_eq!(
        loads.default_zero_amp_nets(&mapped).len(),
        mapped.nets.len()
    );
    let explicit = &mapped.nets[0].name;
    loads.net_currents_a.insert(explicit.clone(), 0.0);
    assert!(!loads.default_zero_amp_nets(&mapped).contains(explicit));
    let expected = expected_reference_spec("power_board");
    assert_eq!(mapped, expected);

    let doc_drc = doc.run_drc().expect("document DRC");
    assert!(doc_drc.passed);

    // Run twice into separate directories and confirm identical bridge outputs.
    let dir_a = ScratchDir::new("ref_a");
    let dir_b = ScratchDir::new("ref_b");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    let report_a = run_eda_thermal_on_document(&doc, &config, dir_a.path(), &mut db_a)
        .expect("run bridge on mapped document (a)");
    let report_b = run_eda_thermal_on_document(&doc, &config, dir_b.path(), &mut db_b)
        .expect("run bridge on mapped document (b)");

    assert!(report_a.passed, "reference board should pass all checks");
    assert_eq!(report_a.drc.passed, doc_drc.passed);
    assert_eq!(
        (report_a.drc.routed_nets, report_a.drc.total_nets),
        (doc_drc.routed_nets, doc_drc.total_nets)
    );
    assert_eq!(report_a.drc.violations.len(), doc_drc.violations.len());
    assert!(report_a.enclosure_findings.is_empty());
    assert_eq!(report_a.thermal.components[0].refdes, "U1");
    assert!((report_a.thermal.component_power_w - 0.675).abs() < 1e-12);
    assert!(report_a.thermal.energy_balance_rel_error <= 1e-6);
    assert!(!report_a.thermal.via_heat_flow_modelled);

    // Existing preset / demo output stays byte-identical across all 7 artifacts.
    let expected_sha256: [(&str, &str); 7] = [
        (
            "board",
            "c514375ca0b08f7f235ad093abaecf205c4a299bc386df38c2f91506ff22141f",
        ),
        (
            "mesh",
            "db9f9e55971349ee05beb7c7ce64c0acbfbb17ce972428edb8a91d3459875818",
        ),
        (
            "drc",
            "97bc05b939c4485596d902c99ba4aca351734f5312631f3bcd75156c158ddf3b",
        ),
        (
            "heatmap",
            "5bb206cca727c8867cbd14d7eb2dc7963d662dbfd345d01750143b6f0394bc59",
        ),
        (
            "hotspots_json",
            "95efe41203086d81a60e7c176fc31cc838a98d52d65bfee8ec757f32a18302a6",
        ),
        (
            "hotspots_csv",
            "da9ca63b917405dd6bf6d6ba1c9e3fa185421bc4b7d517a227a754228f4dfc7e",
        ),
        (
            "manifest",
            "b5d3dde643343457cf4b58d3dbe8076b78da292b4cf2566f3c2270f20743b37f",
        ),
    ];

    assert_eq!(report_a.thermal, report_b.thermal);
    assert_eq!(report_a.field, report_b.field);
    assert_eq!(report_a.artifacts.len(), report_b.artifacts.len());
    for ((a, b), (exp_role, exp_hash)) in report_a
        .artifacts
        .iter()
        .zip(&report_b.artifacts)
        .zip(expected_sha256)
    {
        assert_eq!(a.role, b.role);
        assert_eq!(a.role, exp_role);
        assert_eq!(
            a.sha256, b.sha256,
            "artifact `{}` must be deterministic",
            a.role
        );
        assert_eq!(
            a.sha256, exp_hash,
            "artifact `{}` must stay byte-identical to baseline preset",
            a.role
        );
    }

    // Legacy preset with `design_rules: None` produces the exact same bytes.
    let mut legacy_preset = expected;
    legacy_preset.design_rules = None;
    let dir_c = ScratchDir::new("ref_legacy_preset");
    let mut db_c = AssetDb::new();
    let report_c = run_eda_cad_thermal_bridge(&legacy_preset, dir_c.path(), &mut db_c)
        .expect("run legacy preset");
    for (a, (exp_role, exp_hash)) in report_c.artifacts.iter().zip(expected_sha256) {
        assert_eq!(a.role, exp_role);
        assert_eq!(a.sha256, exp_hash);
    }
}

#[test]
fn builtin_reference_regulator_sensor_board_maps_and_solves_with_pad_derived_bodies() {
    let mut doc =
        EdaBoardDocument::reference_regulator_sensor_board().expect("builtin reference board");
    let route_summary = doc.route().expect("route builtin reference board");
    assert_eq!(route_summary.routed_nets, 7);

    // Supply power + height for all 6 components without explicit body_size_mm,
    // exercising deterministic pad-envelope body derivation (including Circle TH pads,
    // BottomCopper C1, and 90-degree rotated D1).
    let config = EdaThermalAdapterConfig::for_board_size(doc.width_mm, doc.height_mm)
        .with_component_load("J1", ComponentThermalInput::new(0.02, 8.5))
        .with_component_load("U1", ComponentThermalInput::new(0.45, 1.8))
        .with_component_load("C1", ComponentThermalInput::new(0.0, 1.25))
        .with_component_load("U2", ComponentThermalInput::new(0.08, 1.75))
        .with_component_load("R1", ComponentThermalInput::new(0.03, 0.6))
        .with_component_load("D1", ComponentThermalInput::new(0.02, 0.8))
        .with_net_current("VIN_5V", 0.3)
        .with_net_current("VCC_3V3", 0.25)
        .with_net_current("GND", 0.3);

    let spec = eda_thermal_spec_from_document(&doc, &config).expect("map builtin board");
    assert_eq!(spec.name, "sensor_ldo_rev1");
    assert_eq!((spec.board_width_mm, spec.board_height_mm), (60.0, 40.0));
    assert_eq!(spec.components.len(), 6);
    assert_eq!(spec.nets.len(), 7);
    assert_eq!(spec.mounting_holes.len(), 4);
    assert!(!spec.traces.is_empty());

    // Verify J1 through-hole pads preserved drill, ThroughHole layers, and circular shape.
    let j1 = spec.components.iter().find(|c| c.refdes == "J1").unwrap();
    for pad in &j1.pads {
        assert_eq!(pad.drill_mm, Some(0.8));
        assert_eq!(pad.layers, Some(PadLayers::ThroughHole));
        assert_eq!(pad.shape, Some(PadShape::Circle { diameter_mm: 1.5 }));
    }
    assert!(
        !doc.board.vias.is_empty(),
        "auto-routed board must use vias"
    );
    assert_eq!(spec.vias.len(), doc.board.vias.len());

    // Verify bottom-side C1 and 90-degree rotated D1 preserved side/rotation and derived body sizes.
    let c1 = spec.components.iter().find(|c| c.refdes == "C1").unwrap();
    assert_eq!(c1.side, Layer::BottomCopper);
    assert!((c1.body_width_mm - 4.2).abs() < 1e-12);
    assert!((c1.body_depth_mm - 1.3).abs() < 1e-12);

    let d1 = spec.components.iter().find(|c| c.refdes == "D1").unwrap();
    assert_eq!(d1.rotation_deg, 90.0);

    // Unlisted signal nets default to 0.0 A.
    let sda = spec.nets.iter().find(|n| n.name == "I2C_SDA").unwrap();
    assert_eq!(sda.current_a, 0.0);

    // Run full thermal bridge on the auto-routed 6-component board.
    let doc_drc = doc.run_drc().expect("document DRC");
    assert!(
        doc_drc.passed && doc_drc.violations.is_empty(),
        "document DRC should pass: {:?}",
        doc_drc.violations
    );
    let dir = ScratchDir::new("builtin_sensor_ldo");
    let mut db = AssetDb::new();
    let report = run_eda_thermal_on_document(&doc, &config, dir.path(), &mut db)
        .expect("run thermal bridge on builtin reference board");
    assert_eq!(
        report.drc.passed,
        doc_drc.passed,
        "bridge DRC ({:?}) must match EdaBoardDocument::run_drc ({:?}); board has {} vias",
        report.drc.violations,
        doc_drc.violations,
        doc.board.vias.len()
    );
    assert_eq!(report.drc.violations.len(), doc_drc.violations.len());
    assert_eq!(
        (report.drc.routed_nets, report.drc.total_nets),
        (doc_drc.routed_nets, doc_drc.total_nets)
    );
    assert!(
        report.passed,
        "routed builtin reference board should pass end to end"
    );
    assert_eq!(report.board.vias, doc.board.vias);
    assert!(!report.thermal.via_heat_flow_modelled);

    let board_json = fs::read_to_string(&report.artifact("board").unwrap().path).unwrap();
    assert!(board_json.contains("\"vias\": ["));
    let hotspots_json =
        fs::read_to_string(&report.artifact("hotspots_json").unwrap().path).unwrap();
    assert!(hotspots_json.contains(&format!("\"via_count\": {}", doc.board.vias.len())));
    assert!(hotspots_json.contains("\"via_heat_flow_modelled\": false"));
    assert!(hotspots_json.contains("\"via_heat_flow\": \"ignored\""));

    assert_eq!(report.thermal.components[0].refdes, "U1");
    assert!(report.thermal.energy_balance_rel_error <= 1e-6);
    assert!(report.thermal.max_c > report.thermal.ambient_c);
}

fn build_routed_two_layer_via_document(name: &str) -> EdaBoardDocument {
    let mut doc = EdaBoardDocument::new(name, 50.0, 36.0).expect("new two-layer document");
    doc.rules.min_clearance_mm = 0.2;
    doc.rules.min_trace_width_mm = 0.25;

    doc.add_component(SchematicComponent {
        refdes: "J1".to_string(),
        footprint: "HDR-1x2".to_string(),
        value: "PWR".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })
    .expect("add J1");

    doc.add_component(SchematicComponent {
        refdes: "U1".to_string(),
        footprint: "SOIC-2".to_string(),
        value: "DRV".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })
    .expect("add U1");

    doc.add_component(SchematicComponent {
        refdes: "C1".to_string(),
        footprint: "0805".to_string(),
        value: "1uF".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })
    .expect("add C1");

    doc.add_net(SchematicNet {
        name: "VCC".to_string(),
        pins: vec![
            PinRef::new("J1", "1"),
            PinRef::new("U1", "1"),
            PinRef::new("C1", "1"),
        ],
    })
    .expect("add VCC");
    doc.add_net(SchematicNet {
        name: "GND".to_string(),
        pins: vec![
            PinRef::new("J1", "2"),
            PinRef::new("U1", "2"),
            PinRef::new("C1", "2"),
        ],
    })
    .expect("add GND");

    doc.compile_netlist().expect("compile netlist");

    // J1: plated through-hole circular pads on top side.
    doc.add_placement(FootprintPlacement {
        refdes: "J1".to_string(),
        x_mm: 10.0,
        y_mm: 18.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            PadDef {
                pin: "1".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: -3.0,
                shape: PadShape::Circle { diameter_mm: 1.6 },
                drill_mm: Some(0.8),
                layers: PadLayers::ThroughHole,
            },
            PadDef {
                pin: "2".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: 3.0,
                shape: PadShape::Circle { diameter_mm: 1.6 },
                drill_mm: Some(0.8),
                layers: PadLayers::ThroughHole,
            },
        ],
    })
    .expect("place J1");

    // U1: top SMD pads.
    doc.add_placement(FootprintPlacement {
        refdes: "U1".to_string(),
        x_mm: 36.0,
        y_mm: 18.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            rect_pad("1", -2.0, -3.0, Layer::TopCopper),
            rect_pad("2", -2.0, 3.0, Layer::TopCopper),
        ],
    })
    .expect("place U1");

    // C1: bottom SMD pads.
    doc.add_placement(FootprintPlacement {
        refdes: "C1".to_string(),
        x_mm: 24.0,
        y_mm: 18.0,
        rotation_deg: 0.0,
        side: Layer::BottomCopper,
        pads: vec![
            rect_pad("1", 0.0, -3.0, Layer::BottomCopper),
            rect_pad("2", 0.0, 3.0, Layer::BottomCopper),
        ],
    })
    .expect("place C1");

    let vcc_id = doc
        .board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == "VCC")
        .unwrap()
        .id;
    let gnd_id = doc
        .board
        .netlist
        .nets
        .iter()
        .find(|n| n.name == "GND")
        .unwrap()
        .id;

    // Route VCC: J1.1 (PTH) --Bottom--> C1.1 (Bottom SMD) --Bottom--> Via(29, 15) --Top--> U1.1 (Top SMD).
    push_polyline(
        &mut doc,
        "VCC",
        Layer::BottomCopper,
        &[[10.0, 15.0], [24.0, 15.0], [29.0, 15.0]],
        0.6,
    );
    push_polyline(
        &mut doc,
        "VCC",
        Layer::TopCopper,
        &[[29.0, 15.0], [34.0, 15.0]],
        0.6,
    );
    doc.board.vias.push(Via {
        net_id: vcc_id,
        x_mm: 29.0,
        y_mm: 15.0,
        pad_diameter_mm: 0.8,
        drill_mm: 0.4,
    });

    // Route GND: J1.2 (PTH) --Bottom--> C1.2 (Bottom SMD) --Bottom--> Via(29, 21) --Top--> U1.2 (Top SMD).
    push_polyline(
        &mut doc,
        "GND",
        Layer::BottomCopper,
        &[[10.0, 21.0], [24.0, 21.0], [29.0, 21.0]],
        0.6,
    );
    push_polyline(
        &mut doc,
        "GND",
        Layer::TopCopper,
        &[[29.0, 21.0], [34.0, 21.0]],
        0.6,
    );
    doc.board.vias.push(Via {
        net_id: gnd_id,
        x_mm: 29.0,
        y_mm: 21.0,
        pad_diameter_mm: 0.8,
        drill_mm: 0.4,
    });

    doc
}

#[test]
fn routed_two_layer_board_drc_matches_document_for_clean_and_faulty_vias_and_pth() {
    let config = EdaThermalAdapterConfig::for_board_size(50.0, 36.0)
        .with_component_load(
            "J1",
            ComponentThermalInput::with_body_size(0.05, 6.0, 4.0, 9.0),
        )
        .with_component_load(
            "U1",
            ComponentThermalInput::with_body_size(0.30, 2.0, 6.0, 9.0),
        )
        .with_component_load(
            "C1",
            ComponentThermalInput::with_body_size(0.01, 1.2, 3.0, 8.0),
        )
        .with_net_current("VCC", 0.5)
        .with_net_current("GND", 0.5);

    // 1. Clean routed two-layer board with vias and plated through-hole pads.
    let mut clean_doc = build_routed_two_layer_via_document("two_layer_clean");
    let clean_doc_drc = clean_doc.run_drc().expect("clean document DRC");
    assert!(
        clean_doc_drc.passed && clean_doc_drc.violations.is_empty(),
        "clean two-layer board must pass document DRC: {:?}",
        clean_doc_drc.violations
    );
    let dir_clean = ScratchDir::new("two_layer_clean");
    let mut db_clean = AssetDb::new();
    let clean_report =
        run_eda_thermal_on_document(&clean_doc, &config, dir_clean.path(), &mut db_clean)
            .expect("clean bridge run");
    assert!(clean_report.passed);
    assert_eq!(clean_report.drc.passed, clean_doc_drc.passed);
    assert_eq!(
        (clean_report.drc.routed_nets, clean_report.drc.total_nets),
        (clean_doc_drc.routed_nets, clean_doc_drc.total_nets)
    );
    assert_eq!(
        clean_report.drc.violations.len(),
        clean_doc_drc.violations.len()
    );
    assert!(!clean_report.thermal.via_heat_flow_modelled);

    // Helper comparing bridge DRC against EdaBoardDocument::run_drc on a mutated board.
    let assert_drc_matches = |label: &str,
                              mut doc: EdaBoardDocument,
                              expected_kind: DrcViolationKind| {
        let doc_drc = doc.run_drc().expect("document DRC");
        assert!(!doc_drc.passed, "{label}: expected document DRC to fail");
        let dir = ScratchDir::new(label);
        let mut db = AssetDb::new();
        let report =
            run_eda_thermal_on_document(&doc, &config, dir.path(), &mut db).expect("bridge run");
        assert_eq!(report.drc.passed, doc_drc.passed, "{label}");
        assert!(!report.passed, "{label}");
        assert_eq!(
            (report.drc.routed_nets, report.drc.total_nets),
            (doc_drc.routed_nets, doc_drc.total_nets),
            "{label}"
        );
        let doc_kinds: Vec<DrcViolationKind> = doc_drc.violations.iter().map(|v| v.kind).collect();
        let bridge_kinds: Vec<DrcViolationKind> =
            report.drc.violations.iter().map(|v| v.kind).collect();
        assert_eq!(bridge_kinds, doc_kinds, "{label}");
        assert!(
            bridge_kinds.contains(&expected_kind),
            "{label}: expected {expected_kind:?} in {bridge_kinds:?}"
        );
    };

    // 2. Via annular ring violation.
    let mut bad_ring = build_routed_two_layer_via_document("two_layer_bad_ring");
    bad_ring.board.vias[0].pad_diameter_mm = 0.5; // drill 0.4 -> 0.05 mm ring < 0.15 mm
    assert_drc_matches("bad_via_ring", bad_ring, DrcViolationKind::AnnularRing);

    // 3. Via drill too small.
    let mut bad_drill = build_routed_two_layer_via_document("two_layer_bad_drill");
    bad_drill.board.vias[0].drill_mm = 0.15; // < 0.30 mm min_drill_mm
    assert_drc_matches("bad_via_drill", bad_drill, DrcViolationKind::DrillSize);

    // 4. ThroughHole pad missing drill_mm.
    let mut pth_no_drill = build_routed_two_layer_via_document("two_layer_pth_no_drill");
    pth_no_drill.board.placements[0].pads[0].drill_mm = None;
    assert_drc_matches("pth_no_drill", pth_no_drill, DrcViolationKind::DrillSize);

    // 5. Orphan trace stub caught identically because doc.rules.check_orphan_traces is preserved.
    let mut orphan = build_routed_two_layer_via_document("two_layer_orphan");
    push_polyline(
        &mut orphan,
        "VCC",
        Layer::TopCopper,
        &[[29.0, 15.0], [29.0, 10.0]],
        0.5,
    );
    assert_drc_matches("orphan_stub", orphan, DrcViolationKind::OrphanTrace);
}

#[test]
fn missing_component_power_or_height_returns_error_naming_component() {
    let doc = build_reference_regulator_document("missing_checks");

    // 1. Omitted component entry altogether.
    let mut cfg_missing_entry = reference_adapter_config();
    cfg_missing_entry.component_loads.remove("U1");
    let err = eda_thermal_spec_from_document(&doc, &cfg_missing_entry)
        .expect_err("omitting U1 must fail");
    assert!(
        matches!(
            &err,
            EdaThermalAdapterError::MissingComponentThermal { refdes, .. } if refdes == "U1"
        ),
        "unexpected error: {err:?}"
    );
    assert!(err.to_string().contains("U1"), "error must name U1: {err}");

    // 2. Power missing (None), height supplied.
    let mut cfg_missing_power = reference_adapter_config();
    cfg_missing_power.component_loads.insert(
        "U1".to_string(),
        ComponentThermalInput {
            power_w: None,
            height_mm: Some(3.0),
            body_size_mm: Some((10.0, 10.0)),
        },
    );
    let err = eda_thermal_spec_from_document(&doc, &cfg_missing_power)
        .expect_err("missing U1 power must fail");
    assert!(
        matches!(
            &err,
            EdaThermalAdapterError::MissingComponentThermal { refdes, missing }
                if refdes == "U1" && missing.contains("power")
        ),
        "unexpected error: {err:?}"
    );
    assert!(err.to_string().contains("U1"), "error must name U1: {err}");

    // 3. Height missing (None), power supplied.
    let mut cfg_missing_height = reference_adapter_config();
    cfg_missing_height.component_loads.insert(
        "R1".to_string(),
        ComponentThermalInput {
            power_w: Some(0.125),
            height_mm: None,
            body_size_mm: Some((6.0, 3.0)),
        },
    );
    let err = eda_thermal_spec_from_document(&doc, &cfg_missing_height)
        .expect_err("missing R1 height must fail");
    assert!(
        matches!(
            &err,
            EdaThermalAdapterError::MissingComponentThermal { refdes, missing }
                if refdes == "R1" && missing.contains("height")
        ),
        "unexpected error: {err:?}"
    );
    assert!(err.to_string().contains("R1"), "error must name R1: {err}");

    // 4. Both power and height None.
    let mut cfg_missing_both = reference_adapter_config();
    cfg_missing_both.component_loads.insert(
        "J1".to_string(),
        ComponentThermalInput {
            power_w: None,
            height_mm: None,
            body_size_mm: None,
        },
    );
    let err = eda_thermal_spec_from_document(&doc, &cfg_missing_both)
        .expect_err("missing J1 power+height must fail");
    assert!(
        matches!(
            &err,
            EdaThermalAdapterError::MissingComponentThermal { refdes, .. } if refdes == "J1"
        ),
        "unexpected error: {err:?}"
    );
    assert!(err.to_string().contains("J1"), "error must name J1: {err}");

    // 5. Unknown/unplaced component in component_loads is rejected.
    let cfg_unknown_comp =
        reference_adapter_config().with_component_load("Q99", ComponentThermalInput::new(0.2, 2.0));
    let err = eda_thermal_spec_from_document(&doc, &cfg_unknown_comp)
        .expect_err("unknown component Q99 must fail");
    assert!(matches!(err, EdaThermalAdapterError::UnknownReference(_)));
    assert!(
        err.to_string().contains("Q99"),
        "error must name Q99: {err}"
    );

    // 6. Invalid numeric power/height/net current fail closed.
    let mut cfg_nan_power = reference_adapter_config();
    cfg_nan_power.component_loads.get_mut("U1").unwrap().power_w = Some(f64::NAN);
    let err = eda_thermal_spec_from_document(&doc, &cfg_nan_power).expect_err("NaN power");
    assert!(err.to_string().contains("U1"));

    let mut cfg_zero_height = reference_adapter_config();
    cfg_zero_height
        .component_loads
        .get_mut("R1")
        .unwrap()
        .height_mm = Some(0.0);
    let err = eda_thermal_spec_from_document(&doc, &cfg_zero_height).expect_err("zero height");
    assert!(err.to_string().contains("R1"));

    let cfg_unknown_net = reference_adapter_config().with_net_current("NONEXISTENT_NET", 1.0);
    let err = eda_thermal_spec_from_document(&doc, &cfg_unknown_net).expect_err("unknown net");
    assert!(err.to_string().contains("NONEXISTENT_NET"));
}

#[test]
fn moving_component_in_document_changes_thermal_hotspot_and_temperature() {
    let config = reference_adapter_config();
    let dir_a = ScratchDir::new("move_before");
    let dir_b = ScratchDir::new("move_after");
    let mut db_a = AssetDb::new();
    let mut db_b = AssetDb::new();

    // Baseline: U1 centered at (40, 30), far from the cooled corner mounting holes.
    let mut doc = build_reference_regulator_document("move_test");
    let baseline = run_eda_thermal_on_document(&doc, &config, dir_a.path(), &mut db_a)
        .expect("baseline thermal bridge run");
    assert!(baseline.passed);
    let base_hotspot = baseline.thermal.hotspot_mm;
    let base_u1 = baseline
        .thermal
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .expect("U1 thermal result");
    assert!(
        (35.0..=45.0).contains(&base_hotspot[0]) && (25.0..=35.0).contains(&base_hotspot[1]),
        "baseline hotspot should sit on U1 at (40, 30), got {base_hotspot:?}"
    );

    // Move U1 in the live document to (18, 44), much closer to the (5, 55) cooled mount,
    // and reroute its connected traces to the moved pads.
    {
        let u1 = doc
            .board
            .placements
            .iter_mut()
            .find(|p| p.refdes == "U1")
            .expect("U1 placement");
        u1.x_mm = 18.0;
        u1.y_mm = 44.0;
    }
    doc.clear_routing();
    // U1 pads are now: IN=(12, 41), GND=(12, 47), OUT=(24, 44).
    push_polyline(
        &mut doc,
        "VIN",
        Layer::TopCopper,
        &[[8.0, 26.0], [12.0, 26.0], [12.0, 41.0]],
        1.0,
    );
    push_polyline(
        &mut doc,
        "GND",
        Layer::TopCopper,
        &[[8.0, 30.0], [16.0, 30.0], [16.0, 47.0], [12.0, 47.0]],
        1.0,
    );
    push_polyline(
        &mut doc,
        "VOUT",
        Layer::TopCopper,
        &[[24.0, 44.0], [60.5, 44.0], [60.5, 30.0]],
        1.0,
    );
    push_polyline(
        &mut doc,
        "RET",
        Layer::TopCopper,
        &[
            [67.5, 30.0],
            [70.0, 30.0],
            [70.0, 50.0],
            [20.0, 50.0],
            [20.0, 52.0],
            [8.0, 52.0],
            [8.0, 34.0],
        ],
        1.0,
    );

    let moved = run_eda_thermal_on_document(&doc, &config, dir_b.path(), &mut db_b)
        .expect("moved thermal bridge run");
    let moved_hotspot = moved.thermal.hotspot_mm;
    let moved_u1 = moved
        .thermal
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .expect("moved U1 thermal result");

    // Hotspot must follow U1 to its new body rectangle [13..23, 39..49].
    assert!(
        (13.0..=23.0).contains(&moved_hotspot[0]) && (39.0..=49.0).contains(&moved_hotspot[1]),
        "moved hotspot should sit on U1 at (18, 44), got {moved_hotspot:?}"
    );
    let shift_mm = (moved_hotspot[0] - base_hotspot[0]).hypot(moved_hotspot[1] - base_hotspot[1]);
    assert!(
        shift_mm > 20.0,
        "expected hotspot to shift > 20 mm when moving U1, got {shift_mm:.2} mm"
    );

    // Moving U1 closer to the (5, 55) cooled mounting hole lowers its peak temperature.
    assert!(
        (moved_u1.max_temp_c - base_u1.max_temp_c).abs() > 1.0,
        "expected U1 temperature to change appreciably (before={}, after={})",
        base_u1.max_temp_c,
        moved_u1.max_temp_c
    );
    assert!(
        moved_u1.max_temp_c < base_u1.max_temp_c,
        "U1 closer to cooled mounting hole should run cooler (before={}, after={})",
        base_u1.max_temp_c,
        moved_u1.max_temp_c
    );
}

#[test]
fn inconsistent_or_corrupt_documents_fail_closed() {
    let config = reference_adapter_config();

    // 1. Document width out of sync with board width.
    let mut doc_dim_mismatch = build_reference_regulator_document("dim_mismatch");
    doc_dim_mismatch.width_mm = 90.0;
    let err = eda_thermal_spec_from_document(&doc_dim_mismatch, &config)
        .expect_err("dimension mismatch must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidDocument(_)));

    // 2. Schematic edited without recompiling board netlist.
    let mut doc_stale_netlist = build_reference_regulator_document("stale_netlist");
    doc_stale_netlist
        .add_component(SchematicComponent {
            refdes: "C2".to_string(),
            footprint: "0805".to_string(),
            value: "1uF".to_string(),
            pins: vec![
                SchematicPin {
                    name: "1".to_string(),
                    direction: PinDirection::Passive,
                },
                SchematicPin {
                    name: "2".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .expect("add C2");
    doc_stale_netlist
        .add_net(SchematicNet {
            name: "AUX".to_string(),
            pins: vec![PinRef::new("C2", "1"), PinRef::new("C2", "2")],
        })
        .expect("add AUX net");
    let err = eda_thermal_spec_from_document(&doc_stale_netlist, &config)
        .expect_err("stale netlist must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidDocument(_)));

    // 3. Zero-length trace segment.
    let mut doc_zero_trace = build_reference_regulator_document("zero_trace");
    doc_zero_trace.board.traces.push(TraceSegment {
        net_id: NetId(0),
        layer: Layer::TopCopper,
        start: [20.0, 20.0],
        end: [20.0, 20.0],
        width_mm: 1.0,
    });
    let err = eda_thermal_spec_from_document(&doc_zero_trace, &config)
        .expect_err("zero-length trace must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidDocument(_)));

    // 4. Trace referencing unknown NetId.
    let mut doc_bad_net_id = build_reference_regulator_document("bad_net_id");
    doc_bad_net_id.board.traces.push(TraceSegment {
        net_id: NetId(999),
        layer: Layer::TopCopper,
        start: [20.0, 20.0],
        end: [25.0, 20.0],
        width_mm: 1.0,
    });
    let err = eda_thermal_spec_from_document(&doc_bad_net_id, &config)
        .expect_err("unknown trace net_id must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidDocument(_)));

    // 5. Invalid board name (path traversal).
    let mut doc_bad_name = build_reference_regulator_document("valid_name");
    doc_bad_name.name = "../escape".to_string();
    let err = eda_thermal_spec_from_document(&doc_bad_name, &config)
        .expect_err("path traversal name must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidInput(_)));

    // 6. Empty board (no placements).
    let empty_doc = EdaBoardDocument::new("empty_board", 40.0, 30.0).expect("empty board");
    let err = eda_thermal_spec_from_document(&empty_doc, &EdaThermalAdapterConfig::default())
        .expect_err("empty board must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidDocument(_)));

    // 7. Via referencing unknown NetId.
    let mut doc_bad_via_net = build_reference_regulator_document("bad_via_net");
    doc_bad_via_net.board.vias.push(Via {
        net_id: NetId(999),
        x_mm: 20.0,
        y_mm: 20.0,
        pad_diameter_mm: 0.8,
        drill_mm: 0.4,
    });
    let err = eda_thermal_spec_from_document(&doc_bad_via_net, &config)
        .expect_err("unknown via net_id must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidDocument(_)));

    // 8. Via with invalid drill or non-finite coordinates.
    let mut doc_bad_via_drill = build_reference_regulator_document("bad_via_drill");
    doc_bad_via_drill.board.vias.push(Via {
        net_id: NetId(0),
        x_mm: 20.0,
        y_mm: 20.0,
        pad_diameter_mm: 0.8,
        drill_mm: 0.0,
    });
    let err = eda_thermal_spec_from_document(&doc_bad_via_drill, &config)
        .expect_err("zero via drill must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidDocument(_)));

    let mut doc_nan_via = build_reference_regulator_document("nan_via");
    doc_nan_via.board.vias.push(Via {
        net_id: NetId(0),
        x_mm: f64::NAN,
        y_mm: 20.0,
        pad_diameter_mm: 0.8,
        drill_mm: 0.4,
    });
    let err = eda_thermal_spec_from_document(&doc_nan_via, &config)
        .expect_err("NaN via coordinate must fail");
    assert!(matches!(err, EdaThermalAdapterError::InvalidDocument(_)));
}
