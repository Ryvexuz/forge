//! IW6-C: EDA PCB <-> CAD/Sim thermal and enclosure bridge.
//!
//! Builds a real `eda_pcb` board, runs DRC and IPC-2221 ampacity checks,
//! generates the PCB + enclosure keepout OBJ, solves the board heat balance,
//! renders the heatmap and publishes everything into `AssetDb`.

use desktop_studio::eda_cad_thermal_bridge;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use eda_cad_thermal_bridge::{
    BridgeArtifact, ComponentSpec, EdaThermalBridgeError, EdaThermalBridgeReport,
    EdaThermalBridgeSpec, EnclosureFindingKind, EnclosureSpec, GRID_RANGE, HEATMAP_MAX_PX,
    HOLE_SEGMENTS, KeepoutSpec, MAX_NAME_LEN, MountingHoleSpec, NetSpec, PadSpec, ThermalSpec,
    TraceSpec, URI_PREFIX, bridge_uri_prefix, drc_kind_id, heatmap_size, inferno,
    run_eda_cad_thermal_bridge, trace_cell_fractions, validate_bridge_name,
};
use eda_pcb::{DrcViolationKind, Layer};
use mediaio::limits::DecodeLimits;
use mediaio::png::{PngColorType, decode_png_raw};

const ROLES: [&str; 7] = [
    "board",
    "mesh",
    "drc",
    "heatmap",
    "hotspots_json",
    "hotspots_csv",
    "manifest",
];

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw6c-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn pad(pin: &str, x: f64, y: f64) -> PadSpec {
    PadSpec {
        pin: pin.to_string(),
        rel_x_mm: x,
        rel_y_mm: y,
        width_mm: 1.6,
        height_mm: 1.6,
        drill_mm: None,
        layers: None,
        shape: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn component(
    refdes: &str,
    x: f64,
    y: f64,
    body: (f64, f64),
    height: f64,
    power: f64,
    pads: Vec<PadSpec>,
) -> ComponentSpec {
    ComponentSpec {
        refdes: refdes.to_string(),
        x_mm: x,
        y_mm: y,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        body_width_mm: body.0,
        body_depth_mm: body.1,
        height_mm: height,
        power_w: power,
        pads,
    }
}

fn net(name: &str, pins: &[(&str, &str)], current: f64) -> NetSpec {
    NetSpec {
        name: name.to_string(),
        pins: pins
            .iter()
            .map(|(r, p)| (r.to_string(), p.to_string()))
            .collect(),
        current_a: current,
    }
}

fn trace(net: &str, points: &[[f64; 2]], width: f64) -> TraceSpec {
    TraceSpec {
        net: net.to_string(),
        layer: Layer::TopCopper,
        points_mm: points.to_vec(),
        width_mm: width,
    }
}

/// 80 x 60 mm two-layer power board: connector J1, regulator U1 and load
/// resistor R1, four corner mounting holes and an antenna keepout. Loads are
/// sized for bare FR-4 without a copper pour under mild airflow, so the board
/// stays under its 105 C limit (2 W in U1 would reach ~280 C).
fn reference_spec(name: &str) -> EdaThermalBridgeSpec {
    EdaThermalBridgeSpec {
        name: name.to_string(),
        board_width_mm: 80.0,
        board_height_mm: 60.0,
        board_thickness_mm: 1.6,
        copper_oz: 1.0,
        clearance_mm: 0.2,
        min_trace_width_mm: 0.25,
        design_rules: None,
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
            component(
                "J1",
                8.0,
                30.0,
                (5.0, 12.0),
                8.0,
                0.05,
                vec![pad("1", 0.0, -4.0), pad("2", 0.0, 0.0), pad("3", 0.0, 4.0)],
            ),
            component(
                "U1",
                40.0,
                30.0,
                (10.0, 10.0),
                3.0,
                0.5,
                vec![
                    pad("IN", -6.0, -3.0),
                    pad("GND", -6.0, 3.0),
                    pad("OUT", 6.0, 0.0),
                ],
            ),
            component(
                "R1",
                64.0,
                30.0,
                (6.0, 3.0),
                1.0,
                0.125,
                vec![pad("1", -3.5, 0.0), pad("2", 3.5, 0.0)],
            ),
        ],
        nets: vec![
            net("VIN", &[("J1", "1"), ("U1", "IN")], 1.5),
            net("GND", &[("J1", "2"), ("U1", "GND")], 1.5),
            net("VOUT", &[("U1", "OUT"), ("R1", "1")], 1.0),
            net("RET", &[("R1", "2"), ("J1", "3")], 1.0),
        ],
        traces: vec![
            trace("VIN", &[[8.0, 26.0], [34.0, 27.0]], 1.0),
            trace("GND", &[[8.0, 30.0], [30.0, 30.0], [34.0, 33.0]], 1.0),
            trace("VOUT", &[[46.0, 30.0], [60.5, 30.0]], 1.0),
            trace(
                "RET",
                &[
                    [67.5, 30.0],
                    [70.0, 30.0],
                    [70.0, 50.0],
                    [8.0, 50.0],
                    [8.0, 34.0],
                ],
                1.0,
            ),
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

fn run(spec: &EdaThermalBridgeSpec, dir: &Path) -> (EdaThermalBridgeReport, AssetDb) {
    let mut db = AssetDb::new();
    let report = run_eda_cad_thermal_bridge(spec, dir, &mut db).expect("bridge run");
    (report, db)
}

fn artifact<'a>(report: &'a EdaThermalBridgeReport, role: &str) -> &'a BridgeArtifact {
    report
        .artifact(role)
        .unwrap_or_else(|| panic!("missing artifact {role}"))
}

fn read_text(report: &EdaThermalBridgeReport, role: &str) -> String {
    std::fs::read_to_string(&artifact(report, role).path).expect("artifact text")
}

#[test]
fn happy_path_builds_checks_meshes_solves_and_publishes() {
    let dir = scratch("happy");
    let spec = reference_spec("power_board");
    let (report, db) = run(&spec, &dir);

    assert_eq!(report.name, "power_board");
    assert_eq!(report.out_dir, dir.join("power_board"));
    assert!(report.passed, "reference board must pass: {report:#?}");

    // Real eda_pcb board.
    assert_eq!(report.board.placements.len(), 3);
    assert_eq!(report.board.mounting_holes.len(), 4);
    assert_eq!(report.board.keepouts.len(), 1);
    assert_eq!(report.board.netlist.nets.len(), 4);
    assert_eq!(report.board.traces.len(), 1 + 2 + 1 + 4);
    assert_eq!(
        report.board.component_metadata["U1"].footprint,
        "BODY_10x10x3"
    );
    assert_eq!(report.board.component_metadata["U1"].value, "0.5W");

    // DRC: clean and fully routed.
    assert!(report.drc.passed, "{:#?}", report.drc.violations);
    assert!(report.drc.violations.is_empty());
    assert_eq!((report.drc.routed_nets, report.drc.total_nets), (4, 4));
    assert_eq!(report.drc.count(DrcViolationKind::UnroutedNet), 0);

    // Ampacity: every segment carries its net current and is within rating.
    assert_eq!(report.trace_ampacity.len(), report.board.traces.len());
    assert!(report.ampacity_violations.is_empty());
    for (k, a) in report.trace_ampacity.iter().enumerate() {
        assert_eq!(a.segment_index, k);
        assert!(a.within_rating, "{a:?}");
        assert_eq!(a.layer, Layer::TopCopper);
        assert_eq!(a.width_mm, 1.0);
        let net = &spec.traces[a.trace_index].net;
        assert_eq!(&a.net, net);
        let current = spec.nets.iter().find(|n| &n.name == net).unwrap().current_a;
        assert_eq!(a.current_a, current);
        let req = a
            .required_width_mm
            .expect("loaded trace has a required width");
        assert!(req > 0.1 && req < 1.0, "required width {req}");
        let max = a
            .max_current_a
            .expect("1 mm trace is within IPC-2221 range");
        assert!(max > current, "max {max} vs {current}");
        // 1 oz copper: R = rho L / (w t) with rho(25 C) ~ 1.758e-8.
        let rho = 1.724e-8 * (1.0 + 0.00393 * 5.0);
        let expect_r = rho * (a.length_mm * 1e-3) / (1e-3 * 1.378 * 0.0254e-3);
        assert!((a.resistance_ohm - expect_r).abs() < 1e-9 * expect_r.max(1.0));
        assert!((a.voltage_drop_v - current * a.resistance_ohm).abs() < 1e-15);
        assert!((a.joule_w - current * current * a.resistance_ohm).abs() < 1e-15);
    }
    let vout = &report.trace_ampacity[3];
    assert_eq!(vout.net, "VOUT");
    assert!((vout.length_mm - 14.5).abs() < 1e-12);

    // Enclosure / keepout checks.
    assert!(report.enclosure_findings.is_empty());

    // Thermal field.
    let t = &report.thermal;
    let f = &report.field;
    assert_eq!((f.nx, f.ny), (80, 60));
    assert_eq!((f.cell_width_mm, f.cell_height_mm), (1.0, 1.0));
    assert_eq!(f.temps_c.len(), 80 * 60);
    assert_eq!(t.ambient_c, 25.0);
    assert!(t.min_c > 25.0 && t.max_c > t.mean_c && t.mean_c > t.min_c);
    assert!((t.component_power_w - 0.675).abs() < 1e-12);
    // Sum of the per-segment I^2 R rows; ~0.5 mOhm/mm on 1 mm 1 oz copper
    // over 26 + 26.5 mm at 1.5 A and 14.5 + 100.5 mm at 1 A gives ~0.117 W.
    let joule_rows: f64 = report.trace_ampacity.iter().map(|a| a.joule_w).sum();
    assert!((t.trace_joule_w - joule_rows).abs() <= 1e-15);
    assert!(
        (0.10..0.13).contains(&t.trace_joule_w),
        "{}",
        t.trace_joule_w
    );
    assert!((t.total_power_w - (t.component_power_w + t.trace_joule_w)).abs() < 1e-12);
    assert!((t.heat_out_w - t.total_power_w).abs() <= 1e-6 * t.total_power_w);
    assert!(t.energy_balance_rel_error <= 1e-6);
    assert!(t.cg_iterations > 0);
    let hottest = &t.components[0];
    assert_eq!(hottest.refdes, "U1");
    assert!(hottest.max_temp_c >= hottest.mean_temp_c);
    assert!((hottest.rise_c - (hottest.max_temp_c - 25.0)).abs() < 1e-12);
    assert_eq!(hottest.power_w, 0.5);
    assert!(t.components.iter().all(|c| !c.over_limit));
    assert!((hottest.max_temp_c - t.max_c).abs() < 1e-9);
    let [hx, hy] = t.hotspot_mm;
    assert!((35.0..=45.0).contains(&hx) && (25.0..=35.0).contains(&hy));
    let max_cell = (0..f.ny)
        .flat_map(|j| (0..f.nx).map(move |i| (i, j)))
        .max_by(|a, b| f.at(a.0, a.1).total_cmp(&f.at(b.0, b.1)))
        .unwrap();
    assert_eq!(f.cell_center_mm(max_cell.0, max_cell.1), t.hotspot_mm);
    // The board corners sit on the cooled mounting holes.
    assert!(f.at(5, 5) < f.at(40, 30));

    // Mesh: drilled board with 4 holes (genus 4), 3 bodies, 4 standoffs, enclosure.
    let m = &report.mesh;
    let names: Vec<&str> = m.bodies.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "pcb_board",
            "component_J1",
            "component_U1",
            "component_R1",
            "mount_clearance_0",
            "mount_clearance_1",
            "mount_clearance_2",
            "mount_clearance_3",
            "enclosure_keepout",
        ]
    );
    assert!(m.bodies.iter().all(|b| b.watertight));
    let board = &m.bodies[0];
    assert_eq!(board.euler_characteristic, 2 - 2 * 4);
    let n = HOLE_SEGMENTS as f64;
    let hole_area = 0.5 * n * 1.6 * 1.6 * (std::f64::consts::TAU / n).sin();
    let expect_board = (80.0 * 60.0 - 4.0 * hole_area) * 1.6;
    assert!(
        (board.volume_mm3 - expect_board).abs() < 1e-6,
        "{}",
        board.volume_mm3
    );
    assert!((m.bodies[2].volume_mm3 - 300.0).abs() < 1e-9);
    let standoff_area = 0.5 * n * 4.1 * 4.1 * (std::f64::consts::TAU / n).sin();
    assert!((m.bodies[4].volume_mm3 - standoff_area * (5.0 + 1.6 + 10.0)).abs() < 1e-6);
    assert!(m.bodies[1..].iter().all(|b| b.euler_characteristic == 2));
    assert_eq!(m.enclosure_bounds_mm, [-2.0, -2.0, -5.0, 82.0, 62.0, 11.6]);
    assert_eq!(
        m.total_vertices,
        m.bodies.iter().map(|b| b.vertices).sum::<usize>()
    );
    assert_eq!(
        m.total_triangles,
        m.bodies.iter().map(|b| b.triangles).sum::<usize>()
    );
    assert_eq!(m.bodies[2].triangles, 12);
    assert_eq!(m.bodies[4].triangles, 4 * HOLE_SEGMENTS);

    let obj = read_text(&report, "mesh");
    let count = |prefix: &str| obj.lines().filter(|l| l.starts_with(prefix)).count();
    assert_eq!(count("v "), m.total_vertices);
    assert_eq!(count("f "), m.total_triangles);
    assert_eq!(count("o "), m.bodies.len());
    let max_index = obj
        .lines()
        .filter_map(|l| l.strip_prefix("f "))
        .flat_map(|l| l.split(' ').map(|v| v.parse::<usize>().unwrap()))
        .max()
        .unwrap();
    assert_eq!(max_index, m.total_vertices);

    // Heatmap PNG decodes to the reported RGBA.
    let (w, h) = report.heatmap_size;
    assert_eq!((w, h), heatmap_size(80.0, 60.0));
    assert_eq!((w, h), (HEATMAP_MAX_PX, 288));
    let png = std::fs::read(&artifact(&report, "heatmap").path).unwrap();
    let decoded = decode_png_raw(&png, &DecodeLimits::standard_4k()).expect("PNG decodes");
    assert_eq!((decoded.width, decoded.height), (w, h));
    assert_eq!(decoded.bit_depth, 8);
    assert_eq!(decoded.color_type, PngColorType::Rgba);
    assert_eq!(decoded.data, report.heatmap_rgba);
    assert_eq!(report.heatmap_rgba.len(), (w * h * 4) as usize);
    // Component outlines (white) and drilled holes (black) are overlaid.
    assert!(
        report
            .heatmap_rgba
            .chunks(4)
            .any(|p| p == [255, 255, 255, 255])
    );
    assert!(report.heatmap_rgba.chunks(4).any(|p| p == [0, 0, 0, 255]));

    // Reports.
    let hot_json = read_text(&report, "hotspots_json");
    assert!(hot_json.contains("\"schema\": \"forge.eda_thermal_hotspots.v1\""));
    assert!(hot_json.contains(&format!("\"png_sha256\": \"{}\"", sha256_hex(&png))));
    let csv = read_text(&report, "hotspots_csv");
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(
        lines[0],
        "refdes,power_w,max_temp_c,mean_temp_c,rise_c,over_limit"
    );
    assert_eq!(lines.len(), 4);
    assert!(lines[1].starts_with("U1,5e-1,"));
    assert!(lines[1].ends_with(",false"));
    let checks = read_text(&report, "drc");
    assert!(checks.contains("\"drc\": {\"passed\": true, \"routed_nets\": 4, \"total_nets\": 4"));
    assert!(checks.contains("\"enclosure_findings\": []"));
    let board_json = read_text(&report, "board");
    assert!(board_json.contains("\"refdes\": \"U1\""));
    assert!(board_json.contains("\"trace_segments\""));

    // AssetDb publish with digests and dependency edges.
    assert_eq!(db.asset_count(), ROLES.len());
    let roles: Vec<&str> = report.artifacts.iter().map(|a| a.role).collect();
    assert_eq!(roles, ROLES);
    let prefix = bridge_uri_prefix("power_board");
    assert_eq!(prefix, format!("{URI_PREFIX}/power_board"));
    for a in &report.artifacts {
        assert!(a.uri.starts_with(&prefix), "{}", a.uri);
        let bytes = std::fs::read(&a.path).unwrap();
        assert_eq!(bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&bytes), a.sha256);
        let rec = db.get_by_uri(&a.uri).expect("published");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, a.kind);
        assert_eq!(rec.payload.as_slice(), bytes.as_slice());
        assert_eq!(rec.metadata.get("role").map(String::as_str), Some(a.role));
        assert_eq!(rec.metadata.get("sha256"), Some(&a.sha256));
    }
    assert_eq!(artifact(&report, "mesh").kind, AssetKind::Mesh);
    assert_eq!(artifact(&report, "heatmap").kind, AssetKind::Texture);
    let id = |role: &str| artifact(&report, role).asset_id;
    let deps = |role: &str| {
        db.dependencies(id(role))
            .into_iter()
            .collect::<BTreeSet<_>>()
    };
    for role in ["mesh", "drc", "heatmap"] {
        assert_eq!(deps(role), BTreeSet::from([id("board")]), "{role}");
    }
    assert_eq!(
        deps("hotspots_json"),
        BTreeSet::from([id("board"), id("heatmap")])
    );
    assert_eq!(deps("hotspots_csv"), BTreeSet::from([id("hotspots_json")]));
    assert_eq!(deps("manifest").len(), ROLES.len() - 1);
    assert!(db.dependencies(id("board")).is_empty());
    let downstream: BTreeSet<_> = db.transitive_dependents(id("board")).into_iter().collect();
    for role in &ROLES[1..] {
        assert!(downstream.contains(&id(role)), "{role}");
    }
    let manifest = read_text(&report, "manifest");
    for a in report.artifacts.iter().filter(|a| a.role != "manifest") {
        assert!(manifest.contains(&a.sha256), "{}", a.role);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn repeated_runs_are_byte_identical() {
    let spec = reference_spec("determinism");
    let (dir_a, dir_b) = (scratch("det-a"), scratch("det-b"));
    let (a, _) = run(&spec, &dir_a);
    let (b, _) = run(&spec, &dir_b);
    assert_eq!(a.field, b.field);
    assert_eq!(a.thermal, b.thermal);
    assert_eq!(a.heatmap_rgba, b.heatmap_rgba);
    for role in ROLES {
        let (pa, pb) = (&artifact(&a, role).path, &artifact(&b, role).path);
        assert_ne!(pa, pb);
        assert_eq!(
            std::fs::read(pa).unwrap(),
            std::fs::read(pb).unwrap(),
            "{role}"
        );
        assert_eq!(artifact(&a, role).sha256, artifact(&b, role).sha256);
    }
    // Re-running into the same directory and database overwrites in place.
    let mut db = AssetDb::new();
    let first = run_eda_cad_thermal_bridge(&spec, &dir_a, &mut db).unwrap();
    let second = run_eda_cad_thermal_bridge(&spec, &dir_a, &mut db).unwrap();
    assert_eq!(db.asset_count(), ROLES.len());
    assert_eq!(first.artifacts.len(), second.artifacts.len());
    for (x, y) in first.artifacts.iter().zip(&second.artifacts) {
        assert_eq!((x.asset_id, &x.sha256), (y.asset_id, &y.sha256));
    }
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

/// A single heater covering the whole board, with no mount conductance and
/// no traces, must give the exact uniform rise `P / (2 h A)`.
fn uniform_spec(name: &str, power: f64) -> EdaThermalBridgeSpec {
    let mut spec = reference_spec(name);
    spec.board_width_mm = 50.0;
    spec.board_height_mm = 40.0;
    spec.mounting_holes.clear();
    spec.keepouts.clear();
    spec.components = vec![
        component(
            "H1",
            25.0,
            20.0,
            (50.0, 40.0),
            1.0,
            power,
            vec![pad("1", -5.0, 0.0)],
        ),
        component(
            "H2",
            25.0,
            20.0,
            (2.0, 2.0),
            1.0,
            0.0,
            vec![pad("1", 5.0, 0.0)],
        ),
    ];
    spec.nets = vec![net("N", &[("H1", "1"), ("H2", "1")], 0.0)];
    spec.traces = vec![trace("N", &[[20.0, 20.0], [30.0, 20.0]], 0.5)];
    spec.thermal.mount_conductance_w_k = 0.0;
    spec.thermal.grid_nx = 25;
    spec.thermal.grid_ny = 20;
    spec
}

#[test]
fn uniform_heater_matches_analytic_rise_and_scales_linearly() {
    let dir = scratch("uniform");
    let (one, _) = run(&uniform_spec("uniform_1w", 1.0), &dir);
    // Zero current on the only net: no Joule heat, copper only adds spreading.
    assert_eq!(one.thermal.trace_joule_w, 0.0);
    assert_eq!(one.trace_ampacity[0].required_width_mm, None);
    assert_eq!(one.trace_ampacity[0].voltage_drop_v, 0.0);
    let expected_rise = 1.0 / (2.0 * 15.0 * 50e-3 * 40e-3);
    for &t in &one.field.temps_c {
        assert!((t - 25.0 - expected_rise).abs() < 1e-8, "{t}");
    }
    let (two, _) = run(&uniform_spec("uniform_2w", 2.0), &dir);
    for (a, b) in one.field.temps_c.iter().zip(&two.field.temps_c) {
        assert!(((b - 25.0) - 2.0 * (a - 25.0)).abs() < 1e-8);
    }
    // A zero-power board is valid and stays at ambient.
    let (zero, _) = run(&uniform_spec("uniform_0w", 0.0), &dir);
    assert!(zero.field.temps_c.iter().all(|&t| t == 25.0));
    assert_eq!(zero.thermal.cg_iterations, 0);
    assert!(zero.passed);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn centred_source_gives_mirror_symmetric_field() {
    let dir = scratch("sym");
    let mut spec = uniform_spec("symmetric", 0.0);
    spec.board_width_mm = 60.0;
    spec.board_height_mm = 60.0;
    spec.components = vec![
        component(
            "Q1",
            30.0,
            30.0,
            (6.0, 6.0),
            2.0,
            1.5,
            vec![pad("1", -5.0, 0.0)],
        ),
        component(
            "Q2",
            30.0,
            10.0,
            (2.0, 2.0),
            1.0,
            0.0,
            vec![pad("1", 0.0, 0.0)],
        ),
    ];
    spec.nets = vec![net("N", &[("Q1", "1"), ("Q2", "1")], 0.0)];
    spec.traces.clear();
    spec.thermal.grid_nx = 30;
    spec.thermal.grid_ny = 30;
    spec.thermal.mount_conductance_w_k = 0.25;
    spec.mounting_holes = [[6.0, 6.0], [54.0, 6.0], [6.0, 54.0], [54.0, 54.0]]
        .iter()
        .map(|p| MountingHoleSpec {
            x_mm: p[0],
            y_mm: p[1],
            drill_mm: 3.0,
        })
        .collect();
    let (r, _) = run(&spec, &dir);
    // The net is unrouted, which DRC reports without failing the run.
    assert_eq!(r.drc.count(DrcViolationKind::UnroutedNet), 1);
    assert!(!r.passed);
    let f = &r.field;
    let peak = f.at(15, 15);
    for j in 0..30 {
        for i in 0..30 {
            let v = f.at(i, j);
            assert!((v - f.at(29 - i, j)).abs() < 1e-9);
            assert!((v - f.at(i, 29 - j)).abs() < 1e-9);
            assert!((v - f.at(j, i)).abs() < 1e-9);
            assert!(v <= peak + 1e-12);
        }
    }
    // Monotone decay from the source towards an edge.
    for i in 15..29 {
        assert!(f.at(i, 15) >= f.at(i + 1, 15));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn drc_ampacity_keepout_and_enclosure_findings_are_reported() {
    let dir = scratch("findings");
    let mut spec = reference_spec("faulty_board");
    // VOUT: thin trace detouring through the antenna keepout, carrying far
    // more current than its width allows.
    spec.nets[2].current_a = 6.0;
    spec.traces[2] = trace("VOUT", &[[46.0, 30.0], [55.0, 14.0], [60.5, 30.0]], 0.15);
    // RET runs right past the top-left standoff, and J1 is too tall.
    spec.traces[3] = trace(
        "RET",
        &[
            [67.5, 30.0],
            [70.0, 30.0],
            [70.0, 53.0],
            [7.0, 53.0],
            [8.0, 34.0],
        ],
        1.0,
    );
    spec.components[0].height_mm = 12.0;
    // A sensor in the keepout and inside a standoff clearance.
    spec.components.push(component(
        "S1",
        70.0,
        9.0,
        (8.0, 4.0),
        1.0,
        0.05,
        vec![pad("A", -2.0, 0.0), pad("B", 2.0, 0.0)],
    ));
    spec.nets
        .push(net("SENSE", &[("S1", "A"), ("S1", "B")], 0.0));
    spec.traces
        .push(trace("SENSE", &[[68.0, 9.0], [72.0, 9.0]], 0.3));
    // Push U1 over its temperature limit.
    spec.components[1].power_w = 12.0;
    spec.thermal.max_component_temp_c = 60.0;

    let (r, db) = run(&spec, &dir);
    assert!(!r.passed);
    assert!(!r.drc.passed);
    assert!(
        r.drc.count(DrcViolationKind::TraceWidth) >= 2,
        "{:#?}",
        r.drc.violations
    );
    assert!(r.drc.count(DrcViolationKind::KeepoutViolation) >= 1);
    let tw = r
        .drc
        .violations
        .iter()
        .find(|v| v.kind == DrcViolationKind::TraceWidth)
        .unwrap();
    assert_eq!(tw.measured_mm, 0.15);
    assert_eq!(tw.required_mm, 0.25);
    assert_eq!(tw.layer, Some(Layer::TopCopper));
    assert!(tw.location_mm.iter().all(|c| c.is_finite()));
    assert!(!tw.detail.is_empty());

    // IPC-2221: 6 A needs ~2.9 mm on 1 oz at a 20 C rise.
    let vout: Vec<_> = r
        .trace_ampacity
        .iter()
        .filter(|a| a.net == "VOUT")
        .collect();
    assert_eq!(vout.len(), 2);
    for a in &vout {
        assert!(!a.within_rating);
        let req = a.required_width_mm.unwrap();
        assert!(req > 2.0 && req < 4.0, "{req}");
        assert!(a.max_current_a.unwrap() < 6.0);
    }
    let flagged: Vec<usize> = r
        .ampacity_violations
        .iter()
        .map(|v| v.segment_index)
        .collect();
    let expected: Vec<usize> = vout.iter().map(|a| a.segment_index).collect();
    assert_eq!(flagged, expected);
    for v in &r.ampacity_violations {
        assert_eq!(v.net, "VOUT");
        assert_eq!(v.width_mm, 0.15);
        assert!(v.required_width_mm > 2.0);
    }

    let kinds: BTreeSet<(EnclosureFindingKind, &str)> = r
        .enclosure_findings
        .iter()
        .map(|f| (f.kind, f.subject.as_str()))
        .collect();
    assert!(kinds.contains(&(EnclosureFindingKind::ComponentTooTall, "J1")));
    assert!(kinds.contains(&(EnclosureFindingKind::ComponentInMountingClearance, "S1")));
    assert!(kinds.contains(&(EnclosureFindingKind::ComponentInKeepout, "S1")));
    assert!(kinds.contains(&(EnclosureFindingKind::TraceInMountingClearance, "trace3")));
    assert!(r.enclosure_findings.iter().all(|f| !f.detail.is_empty()));

    let u1 = r
        .thermal
        .components
        .iter()
        .find(|c| c.refdes == "U1")
        .unwrap();
    assert!(u1.over_limit && u1.max_temp_c > 60.0);
    assert_eq!(r.thermal.components[0].refdes, "U1");

    // Findings are reported in the published artifacts, not hidden.
    let checks = read_text(&r, "drc");
    assert!(checks.contains("\"passed\": false"));
    for id in [
        drc_kind_id(DrcViolationKind::TraceWidth),
        drc_kind_id(DrcViolationKind::KeepoutViolation),
        EnclosureFindingKind::ComponentTooTall.id(),
        EnclosureFindingKind::ComponentInMountingClearance.id(),
        EnclosureFindingKind::ComponentInKeepout.id(),
        EnclosureFindingKind::TraceInMountingClearance.id(),
    ] {
        assert!(checks.contains(&format!("\"{id}\"")), "{id}");
    }
    assert!(checks.contains("\"ampacity_violations\": [{\"segment\":"));
    assert!(read_text(&r, "hotspots_csv").contains("U1,1.2e1,"));
    assert!(
        read_text(&r, "hotspots_csv")
            .lines()
            .nth(1)
            .unwrap()
            .ends_with(",true")
    );
    assert_eq!(db.asset_count(), ROLES.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unrouted_net_and_bottom_side_rotated_parts_are_handled() {
    let dir = scratch("bottom");
    let mut spec = reference_spec("bottom_side");
    spec.traces.remove(2); // VOUT left unrouted
    spec.components.push(ComponentSpec {
        refdes: "C9".to_string(),
        x_mm: 30.0,
        y_mm: 15.0,
        rotation_deg: 90.0,
        side: Layer::BottomCopper,
        body_width_mm: 8.0,
        body_depth_mm: 2.0,
        height_mm: 6.0,
        power_w: 0.2,
        pads: vec![pad("1", -3.0, 0.0), pad("2", 3.0, 0.0)],
    });
    assert_eq!(spec.components[3].body_rect_mm(), [29.0, 11.0, 31.0, 19.0]);
    let (r, _) = run(&spec, &dir);
    assert_eq!(r.drc.count(DrcViolationKind::UnroutedNet), 1);
    assert_eq!(r.drc.routed_nets, 3);
    // 6 mm tall below the board but only 5 mm of floor clearance.
    assert_eq!(r.enclosure_findings.len(), 1);
    assert_eq!(
        r.enclosure_findings[0].kind,
        EnclosureFindingKind::ComponentTooTall
    );
    assert_eq!(r.enclosure_findings[0].subject, "C9");
    let c9 = r
        .mesh
        .bodies
        .iter()
        .find(|b| b.name == "component_C9")
        .unwrap();
    assert!((c9.volume_mm3 - 2.0 * 8.0 * 6.0).abs() < 1e-9);
    let obj = read_text(&r, "mesh");
    assert!(obj.contains("v 29.000000 11.000000 -6.000000"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adjacent_standoffs_share_grid_lines_and_stay_watertight() {
    let dir = scratch("dense");
    let mut spec = reference_spec("dense_mounts");
    spec.mounting_holes = [
        [20.0, 45.0],
        [32.0, 45.0],
        [20.0, 12.0],
        [44.0, 45.0],
        [32.0, 12.0],
    ]
    .iter()
    .map(|p| MountingHoleSpec {
        x_mm: p[0],
        y_mm: p[1],
        drill_mm: 2.7,
    })
    .collect();
    spec.traces[3] = trace(
        "RET",
        &[
            [67.5, 30.0],
            [70.0, 30.0],
            [70.0, 56.0],
            [8.0, 56.0],
            [8.0, 34.0],
        ],
        1.0,
    );
    let (r, _) = run(&spec, &dir);
    let board = &r.mesh.bodies[0];
    assert!(board.watertight);
    assert_eq!(board.euler_characteristic, 2 - 2 * 5);
    assert_eq!(r.mesh.bodies.len(), 1 + 3 + 5 + 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_specs_fail_closed_without_writing_or_publishing() {
    type Mutation = (&'static str, Box<dyn Fn(&mut EdaThermalBridgeSpec)>);
    let cases: Vec<Mutation> = vec![
        ("empty name", Box::new(|s| s.name.clear())),
        ("traversal", Box::new(|s| s.name = "../escape".into())),
        ("dot dot", Box::new(|s| s.name = "..".into())),
        ("absolute", Box::new(|s| s.name = "/tmp/abs".into())),
        ("backslash", Box::new(|s| s.name = "a\\b".into())),
        ("control", Box::new(|s| s.name = "a\nb".into())),
        ("unicode", Box::new(|s| s.name = "plat\u{e9}".into())),
        (
            "long name",
            Box::new(|s| s.name = "x".repeat(MAX_NAME_LEN + 1)),
        ),
        ("nan width", Box::new(|s| s.board_width_mm = f64::NAN)),
        ("tiny width", Box::new(|s| s.board_width_mm = 1.0)),
        ("huge height", Box::new(|s| s.board_height_mm = 5000.0)),
        (
            "inf height",
            Box::new(|s| s.board_height_mm = f64::INFINITY),
        ),
        ("zero thickness", Box::new(|s| s.board_thickness_mm = 0.0)),
        (
            "negative thickness",
            Box::new(|s| s.board_thickness_mm = -1.6),
        ),
        (
            "nan thickness",
            Box::new(|s| s.board_thickness_mm = f64::NAN),
        ),
        ("zero clearance", Box::new(|s| s.clearance_mm = 0.0)),
        ("negative clearance", Box::new(|s| s.clearance_mm = -0.1)),
        ("nan clearance", Box::new(|s| s.clearance_mm = f64::NAN)),
        ("copper oz", Box::new(|s| s.copper_oz = 4.0)),
        ("trace width rule", Box::new(|s| s.min_trace_width_mm = 0.0)),
        (
            "negative power",
            Box::new(|s| s.components[1].power_w = -1.0),
        ),
        (
            "nan power",
            Box::new(|s| s.components[1].power_w = f64::NAN),
        ),
        (
            "inf power",
            Box::new(|s| s.components[1].power_w = f64::INFINITY),
        ),
        ("huge power", Box::new(|s| s.components[1].power_w = 1e6)),
        (
            "total power",
            Box::new(|s| {
                s.components.iter_mut().for_each(|c| c.power_w = 1000.0);
                for k in 0..3 {
                    s.components.push(component(
                        &format!("P{k}"),
                        20.0 + 10.0 * k as f64,
                        45.0,
                        (2.0, 2.0),
                        1.0,
                        1000.0,
                        vec![pad("1", 0.0, 0.0)],
                    ));
                }
            }),
        ),
        (
            "duplicate refdes",
            Box::new(|s| s.components[2].refdes = "U1".into()),
        ),
        (
            "bad refdes",
            Box::new(|s| s.components[2].refdes = "R 1".into()),
        ),
        (
            "rotation",
            Box::new(|s| s.components[0].rotation_deg = 45.0),
        ),
        ("body off board", Box::new(|s| s.components[2].x_mm = 79.0)),
        ("zero height", Box::new(|s| s.components[0].height_mm = 0.0)),
        ("no pads", Box::new(|s| s.components[0].pads.clear())),
        (
            "pad nan",
            Box::new(|s| s.components[0].pads[0].rel_x_mm = f64::NAN),
        ),
        (
            "pad size",
            Box::new(|s| s.components[0].pads[0].width_mm = -1.0),
        ),
        ("no components", Box::new(|s| s.components.clear())),
        (
            "hole nan",
            Box::new(|s| s.mounting_holes[0].x_mm = f64::NAN),
        ),
        (
            "hole drill",
            Box::new(|s| s.mounting_holes[0].drill_mm = 0.0),
        ),
        (
            "hole off board",
            Box::new(|s| s.mounting_holes[0].x_mm = 2.0),
        ),
        (
            "holes overlap",
            Box::new(|s| {
                s.mounting_holes[1].x_mm = 10.0;
            }),
        ),
        (
            "keepout inverted",
            Box::new(|s| s.keepouts[0].max_x_mm = 40.0),
        ),
        (
            "keepout off board",
            Box::new(|s| s.keepouts[0].max_y_mm = 61.0),
        ),
        (
            "unknown trace net",
            Box::new(|s| s.traces[0].net = "NOPE".into()),
        ),
        (
            "trace off board",
            Box::new(|s| s.traces[0].points_mm[0] = [-1.0, 26.0]),
        ),
        (
            "trace nan",
            Box::new(|s| s.traces[0].points_mm[1][1] = f64::NAN),
        ),
        (
            "trace one point",
            Box::new(|s| s.traces[0].points_mm.truncate(1)),
        ),
        (
            "zero segment",
            Box::new(|s| s.traces[0].points_mm = vec![[8.0, 26.0], [8.0, 26.0]]),
        ),
        ("trace width", Box::new(|s| s.traces[0].width_mm = 0.0)),
        ("net current", Box::new(|s| s.nets[0].current_a = 50.0)),
        (
            "net negative current",
            Box::new(|s| s.nets[0].current_a = -1.0),
        ),
        (
            "net unknown pin",
            Box::new(|s| s.nets[0].pins[0].1 = "9".into()),
        ),
        ("net single pin", Box::new(|s| s.nets[0].pins.truncate(1))),
        (
            "pin on two nets",
            Box::new(|s| s.nets[1].pins[0] = ("J1".into(), "1".into())),
        ),
        ("duplicate net", Box::new(|s| s.nets[1].name = "VIN".into())),
        (
            "grid small",
            Box::new(|s| s.thermal.grid_nx = GRID_RANGE.0 - 1),
        ),
        (
            "grid large",
            Box::new(|s| s.thermal.grid_ny = GRID_RANGE.1 + 1),
        ),
        ("convection", Box::new(|s| s.thermal.convection_w_m2k = 0.0)),
        (
            "conductivity",
            Box::new(|s| s.thermal.board_conductivity_w_mk = f64::NAN),
        ),
        (
            "mount conductance",
            Box::new(|s| s.thermal.mount_conductance_w_k = -0.1),
        ),
        ("ambient", Box::new(|s| s.thermal.ambient_c = f64::INFINITY)),
        (
            "limit below ambient",
            Box::new(|s| s.thermal.max_component_temp_c = 20.0),
        ),
        ("trace rise", Box::new(|s| s.thermal.max_trace_rise_c = 5.0)),
        (
            "standoff",
            Box::new(|s| s.enclosure.standoff_clearance_mm = 0.0),
        ),
        ("lid", Box::new(|s| s.enclosure.top_clearance_mm = -1.0)),
        (
            "floor",
            Box::new(|s| s.enclosure.bottom_clearance_mm = f64::NAN),
        ),
        ("wall", Box::new(|s| s.enclosure.wall_clearance_mm = -1.0)),
    ];
    let dir = scratch("invalid");
    for (label, mutate) in &cases {
        let mut spec = reference_spec("rejected");
        mutate(&mut spec);
        let mut db = AssetDb::new();
        let err = run_eda_cad_thermal_bridge(&spec, &dir, &mut db)
            .expect_err(&format!("{label} must be rejected"));
        assert!(
            matches!(err, EdaThermalBridgeError::InvalidSpec(_)),
            "{label}: {err:?}"
        );
        assert!(!err.to_string().is_empty());
        assert_eq!(db.asset_count(), 0, "{label} published");
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "{label} wrote files"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn io_failure_is_reported_and_publishes_nothing() {
    let dir = scratch("io");
    // A regular file where the job directory must go.
    std::fs::write(dir.join("blocked"), b"x").unwrap();
    let mut db = AssetDb::new();
    let err = run_eda_cad_thermal_bridge(&reference_spec("blocked"), &dir, &mut db).unwrap_err();
    match &err {
        EdaThermalBridgeError::Io { path, message } => {
            assert!(path.ends_with("blocked"), "{path}");
            assert!(!message.is_empty());
        }
        other => panic!("expected Io, got {other:?}"),
    }
    assert!(err.to_string().contains("cannot write"));
    assert_eq!(db.asset_count(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn helpers_are_stable() {
    assert!(validate_bridge_name("Board_01-rev-B").is_ok());
    for bad in ["", "a/b", "..", "a..b", "C:\\x", "sp ace", "nul\0"] {
        assert!(validate_bridge_name(bad).is_err(), "{bad:?}");
    }
    assert_eq!(inferno(0.0), [0, 0, 4, 255]);
    assert_eq!(inferno(1.0), [252, 255, 164, 255]);
    assert_eq!(inferno(f64::NAN), inferno(0.0));
    assert_eq!(inferno(7.0), inferno(1.0));
    assert_eq!(heatmap_size(100.0, 10.0), (HEATMAP_MAX_PX, 38));
    assert_eq!(heatmap_size(5.0, 1000.0), (16, HEATMAP_MAX_PX));
    assert_eq!(drc_kind_id(DrcViolationKind::ShortCircuit), "short_circuit");
    let all = [
        DrcViolationKind::ShortCircuit,
        DrcViolationKind::CopperClearance,
        DrcViolationKind::TraceWidth,
        DrcViolationKind::DrillSize,
        DrcViolationKind::AnnularRing,
        DrcViolationKind::DrillToCopperClearance,
        DrcViolationKind::DrillToDrillClearance,
        DrcViolationKind::KeepoutViolation,
        DrcViolationKind::BoardEdgeClearance,
        DrcViolationKind::UnroutedNet,
        DrcViolationKind::OrphanTrace,
    ];
    let ids: BTreeSet<&str> = all.iter().map(|&k| drc_kind_id(k)).collect();
    assert_eq!(ids.len(), all.len());
    let errors = [
        EdaThermalBridgeError::InvalidSpec("a".into()),
        EdaThermalBridgeError::Eda("b".into()),
        EdaThermalBridgeError::Geometry("c".into()),
        EdaThermalBridgeError::Thermal("d".into()),
        EdaThermalBridgeError::Render("e".into()),
        EdaThermalBridgeError::AssetDb("f".into()),
    ];
    let shown: BTreeSet<String> = errors.iter().map(ToString::to_string).collect();
    assert_eq!(shown.len(), errors.len());
    let spec = reference_spec("helpers");
    assert!((spec.standoff_radius_mm(&spec.mounting_holes[0]) - 4.1).abs() < 1e-12);
    assert!(spec.validate().is_ok());
}

// ------------------------------------------------- IW6-C-F1 regression tests

/// Every entry of `dir` (file name -> bytes; directories map to `None`).
fn snapshot_dir(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    std::fs::read_dir(dir)
        .expect("read dir")
        .map(|e| {
            let e = e.expect("dir entry");
            let meta = std::fs::symlink_metadata(e.path()).expect("lstat");
            let bytes = meta
                .is_file()
                .then(|| std::fs::read(e.path()).expect("read"));
            (e.file_name().to_string_lossy().into_owned(), bytes)
        })
        .collect()
}

fn expect_io(err: EdaThermalBridgeError, path_suffix: &str) {
    match &err {
        EdaThermalBridgeError::Io { path, .. } => {
            assert!(path.ends_with(path_suffix), "{path} vs {path_suffix}")
        }
        other => panic!("expected Io at {path_suffix}, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn symlinked_out_dir_job_dir_and_artifacts_are_refused() {
    use std::os::unix::fs::symlink;
    let dir = scratch("symlink");
    let victim = dir.join("victim");
    std::fs::create_dir(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), b"precious").unwrap();
    let before = snapshot_dir(&victim);

    // out_dir itself is a symlink.
    let out_link = dir.join("out_link");
    symlink(&victim, &out_link).unwrap();
    let mut db = AssetDb::new();
    let err = run_eda_cad_thermal_bridge(&reference_spec("sl"), &out_link, &mut db).unwrap_err();
    expect_io(err, "out_link");
    assert_eq!(snapshot_dir(&victim), before);
    assert_eq!(db.asset_count(), 0);

    // A missing out_dir below a symlinked component created by the caller is
    // fine, but the job directory may not be a symlink.
    let out = dir.join("out");
    std::fs::create_dir(&out).unwrap();
    symlink(&victim, out.join("sl")).unwrap();
    let err = run_eda_cad_thermal_bridge(&reference_spec("sl"), &out, &mut db).unwrap_err();
    expect_io(err, "sl");
    assert_eq!(snapshot_dir(&victim), before);
    assert_eq!(db.asset_count(), 0);
    // No staging leftovers next to the job directory.
    assert_eq!(
        snapshot_dir(&out).keys().cloned().collect::<Vec<_>>(),
        vec!["sl".to_string()]
    );

    // An artifact target inside a real job directory is a symlink: refused
    // before anything is written, and the link target is untouched.
    let out2 = dir.join("out2");
    let job = out2.join("sl");
    std::fs::create_dir_all(&job).unwrap();
    symlink(victim.join("keep.txt"), job.join("drc_report.json")).unwrap();
    let err = run_eda_cad_thermal_bridge(&reference_spec("sl"), &out2, &mut db).unwrap_err();
    expect_io(err, "drc_report.json");
    assert_eq!(snapshot_dir(&victim), before);
    assert_eq!(
        snapshot_dir(&job).keys().cloned().collect::<Vec<_>>(),
        vec!["drc_report.json".to_string()]
    );
    assert_eq!(snapshot_dir(&out2).len(), 1);
    assert_eq!(db.asset_count(), 0);

    // A fresh nested out_dir is created as real directories and works.
    let nested = dir.join("a").join("b").join("c");
    let report = run_eda_cad_thermal_bridge(&reference_spec("sl"), &nested, &mut db).unwrap();
    assert!(report.out_dir.starts_with(&nested));
    for d in [
        dir.join("a"),
        dir.join("a/b"),
        nested.clone(),
        report.out_dir.clone(),
    ] {
        assert!(
            std::fs::symlink_metadata(&d).unwrap().is_dir(),
            "{}",
            d.display()
        );
    }
    assert_eq!(db.asset_count(), ROLES.len());
    let _ = std::fs::remove_dir_all(&dir);
}

/// IW6-C-F2: POSIX `lstat("link/")` and `lstat("link/.")` follow the link,
/// so a trailing slash or dot must not slip a symlinked `out_dir` past the
/// guard.
#[cfg(unix)]
#[test]
fn symlinked_out_dir_with_trailing_slash_or_dot_is_refused() {
    use std::ffi::OsString;
    use std::os::unix::fs::symlink;
    let dir = scratch("symlink_trailing");
    let victim = dir.join("victim");
    std::fs::create_dir(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), b"precious").unwrap();
    let before = snapshot_dir(&victim);
    let out_link = dir.join("out_link");
    symlink(&victim, &out_link).unwrap();

    for suffix in ["/", "/.", "/./", "//"] {
        let mut raw = OsString::from(out_link.as_os_str());
        raw.push(suffix);
        let out_dir = PathBuf::from(raw);
        // Precondition: the raw path really does resolve through the link.
        let followed = std::fs::symlink_metadata(&out_dir).unwrap();
        assert!(!followed.file_type().is_symlink() && followed.is_dir());

        let mut db = AssetDb::new();
        let err = run_eda_cad_thermal_bridge(&reference_spec("sl"), &out_dir, &mut db).unwrap_err();
        expect_io(err, "out_link");
        assert_eq!(snapshot_dir(&victim), before, "suffix {suffix:?}");
        assert_eq!(db.asset_count(), 0);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_write_leaves_previous_job_dir_and_db_untouched() {
    let dir = scratch("atomic");
    let mut db = AssetDb::new();
    let first = run_eda_cad_thermal_bridge(&reference_spec("atom"), &dir, &mut db).unwrap();
    let job = first.out_dir.clone();
    let db_before: Vec<_> = {
        let mut v: Vec<_> = db.records().cloned().collect();
        v.sort_by(|a, b| a.uri.cmp(&b.uri));
        v
    };

    // Changed inputs so a successful run would rewrite every file, and a
    // directory squatting on the third artifact so the run must fail.
    let mut spec = reference_spec("atom");
    spec.components[1].power_w = 0.4;
    std::fs::remove_file(job.join("drc_report.json")).unwrap();
    std::fs::create_dir(job.join("drc_report.json")).unwrap();
    let before = snapshot_dir(&job);
    let err = run_eda_cad_thermal_bridge(&spec, &dir, &mut db).unwrap_err();
    expect_io(err, "drc_report.json");
    assert_eq!(
        snapshot_dir(&job),
        before,
        "job dir was partially rewritten"
    );
    assert_eq!(
        snapshot_dir(&dir).keys().cloned().collect::<Vec<_>>(),
        vec!["atom".to_string()],
        "staging directory leaked"
    );
    let mut db_after: Vec<_> = db.records().cloned().collect();
    db_after.sort_by(|a, b| a.uri.cmp(&b.uri));
    assert_eq!(db_after, db_before);

    // Once the obstruction is gone the rerun replaces every file in place.
    std::fs::remove_dir(job.join("drc_report.json")).unwrap();
    let second = run_eda_cad_thermal_bridge(&spec, &dir, &mut db).unwrap();
    for a in &second.artifacts {
        assert_eq!(sha256_hex(&std::fs::read(&a.path).unwrap()), a.sha256);
    }
    assert_ne!(
        artifact(&second, "board").sha256,
        artifact(&first, "board").sha256
    );
    assert_eq!(snapshot_dir(&dir).len(), 1);
    assert_eq!(snapshot_dir(&job).len(), ROLES.len());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn asset_db_cycle_leaves_db_and_disk_untouched() {
    let dir = scratch("cycle");
    let mut db = AssetDb::new();
    let prefix = bridge_uri_prefix("cyc");
    let board = db.upsert(
        format!("{prefix}/board.json"),
        AssetKind::Generic,
        b"old board".to_vec(),
        BTreeMap::new(),
    );
    let manifest = db.upsert(
        format!("{prefix}/manifest.json"),
        AssetKind::Generic,
        b"old manifest".to_vec(),
        BTreeMap::new(),
    );
    // The bridge adds manifest -> board, which closes this cycle.
    db.add_dependency(board, manifest).unwrap();
    let records_before: Vec<_> = db.records().cloned().collect();

    let err = run_eda_cad_thermal_bridge(&reference_spec("cyc"), &dir, &mut db).unwrap_err();
    match &err {
        EdaThermalBridgeError::AssetDb(m) => assert!(m.contains("cycle"), "{m}"),
        other => panic!("expected AssetDb cycle error, got {other:?}"),
    }
    assert_eq!(db.asset_count(), 2);
    assert_eq!(db.records().cloned().collect::<Vec<_>>(), records_before);
    assert_eq!(db.dependencies(board), vec![manifest]);
    assert!(db.dependencies(manifest).is_empty());
    assert!(db.dependents(board).is_empty());
    assert!(
        snapshot_dir(&dir).is_empty(),
        "files written on publish failure"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn trace_cell_traversal_is_exact_and_linear_on_high_aspect_grids() {
    let (w, h, nx, ny) = (1000.0, 5.0, 4usize, 160usize);
    let (dx, dy) = (w / nx as f64, h / ny as f64);

    // Full diagonal: each row holds exactly 1/ny of the length, split at the
    // column lines x = 250, 500, 750.
    let cells = trace_cell_fractions([0.0, 0.0], [w, h], nx, ny, dx, dy);
    assert!(cells.len() <= nx + ny + 1, "{}", cells.len());
    let mut per_row = vec![0.0; ny];
    for &(k, f) in &cells {
        per_row[k / nx] += f;
        // The cell holds the midpoint of its own sub-segment.
        assert!(f > 0.0);
    }
    for (j, r) in per_row.iter().enumerate() {
        assert!((r - 1.0 / ny as f64).abs() < 1e-12, "row {j}: {r}");
    }
    let total: f64 = cells.iter().map(|c| c.1).sum();
    assert!((total - 1.0).abs() < 1e-12);
    // Columns 0..4 each own 1/4 of the diagonal.
    let mut per_col = [0.0; 4];
    for &(k, f) in &cells {
        per_col[k % nx] += f;
    }
    for c in per_col {
        assert!((c - 0.25).abs() < 1e-12, "{per_col:?}");
    }
    // Reversed direction visits the same cells with the same fractions.
    let mut rev = trace_cell_fractions([w, h], [0.0, 0.0], nx, ny, dx, dy);
    rev.reverse();
    assert_eq!(rev.len(), cells.len());
    for (a, b) in rev.iter().zip(&cells) {
        assert_eq!(a.0, b.0);
        assert!((a.1 - b.1).abs() < 1e-12);
    }
    // Axis-aligned segment on a grid line stays in one row/column band.
    let along = trace_cell_fractions([0.0, 2.5], [w, 2.5], nx, ny, dx, dy);
    assert_eq!(along.len(), nx);
    assert!(along.iter().all(|&(_, f)| (f - 0.25).abs() < 1e-12));

    // Worst-case input volume: 1024 traces x 64 points zig-zagging across the
    // full board length. Uniform sub-stepping needed ~8e9 samples here.
    let start = std::time::Instant::now();
    let mut segments = 0usize;
    for t in 0..1024usize {
        let pts: Vec<[f64; 2]> = (0..64usize)
            .map(|p| {
                let x = if (p + t) % 2 == 0 { 0.0 } else { w };
                let y = ((t * 7 + p * 13) % 997) as f64 / 997.0 * h;
                [x, y]
            })
            .collect();
        for s in pts.windows(2) {
            let cells = trace_cell_fractions(s[0], s[1], nx, ny, dx, dy);
            assert!(cells.len() <= nx + ny + 1);
            assert!(cells.iter().all(|&(k, f)| k < nx * ny && f > 0.0));
            let sum: f64 = cells.iter().map(|c| c.1).sum();
            assert!((sum - 1.0).abs() < 1e-12, "{sum}");
            segments += 1;
        }
    }
    assert_eq!(segments, 1024 * 63);
    let took = start.elapsed();
    assert!(took.as_secs_f64() < 5.0, "traversal took {took:?}");
}

#[test]
fn high_aspect_board_runs_end_to_end_and_conserves_trace_heat() {
    let dir = scratch("aspect");
    let mut spec = uniform_spec("aspect", 0.0);
    spec.board_width_mm = 1000.0;
    spec.board_height_mm = 5.0;
    spec.components = vec![
        component(
            "A1",
            2.0,
            2.5,
            (2.0, 2.0),
            1.0,
            0.1,
            vec![pad("1", 0.0, 0.0)],
        ),
        component(
            "B1",
            998.0,
            2.5,
            (2.0, 2.0),
            1.0,
            0.1,
            vec![pad("1", 0.0, 0.0)],
        ),
    ];
    spec.nets = vec![net("N", &[("A1", "1"), ("B1", "1")], 2.0)];
    spec.traces = vec![trace("N", &[[2.0, 2.5], [500.0, 0.5], [998.0, 2.5]], 0.3)];
    spec.enclosure.wall_clearance_mm = 1.0;
    spec.thermal.grid_nx = 4;
    spec.thermal.grid_ny = 160;
    let start = std::time::Instant::now();
    let (report, _db) = run(&spec, &dir);
    assert!(start.elapsed().as_secs_f64() < 30.0);
    let t = &report.thermal;
    let joule: f64 = report.trace_ampacity.iter().map(|a| a.joule_w).sum();
    assert!(joule > 0.0);
    assert!((t.trace_joule_w - joule).abs() <= 1e-12 * joule);
    assert!((t.total_power_w - (t.component_power_w + t.trace_joule_w)).abs() < 1e-15);
    assert!((t.heat_out_w - t.total_power_w).abs() <= 1e-6 * t.total_power_w);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn component_overhanging_board_edge_by_snap_keeps_all_its_power() {
    let dir = scratch("overhang");
    let mut spec = uniform_spec("overhang", 0.0);
    // A 10 um body overhanging the left edge by 0.5 nm (within the 1 nm
    // snap): 5e-8 of its area is off the board, so dividing by the body area
    // would silently drop 5e-8 W of its 1 W.
    spec.components[1] = component(
        "H2",
        0.005 - 0.5e-9,
        20.0,
        (0.01, 0.01),
        1.0,
        1.0,
        vec![pad("1", 5.0, 5.0)],
    );
    let (report, _db) = run(&spec, &dir);
    let t = &report.thermal;
    assert!((t.component_power_w - 1.0).abs() < 1e-15);
    assert!((t.total_power_w - (t.component_power_w + t.trace_joule_w)).abs() < 1e-15);
    assert!(
        (t.heat_out_w - t.total_power_w).abs() <= 1e-9 * t.total_power_w,
        "heat out {} vs injected {}",
        t.heat_out_w,
        t.total_power_w
    );
    assert!(t.energy_balance_rel_error <= 1e-9);
    let _ = std::fs::remove_dir_all(&dir);
}
