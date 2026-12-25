//! Check failure, retry and independently regenerated outputs with real artifacts.
use crate::scratch;
use asset_db::{AssetDb, AssetKind, sha256_hex};
use desktop_studio::eda_cad_thermal_bridge::{
    ComponentSpec, EdaThermalBridgeError, EdaThermalBridgeReport, EdaThermalBridgeSpec,
    EnclosureSpec, NetSpec, PadSpec, ThermalSpec, TraceSpec, ViaSpec, run_eda_cad_thermal_bridge,
};
use eda_pcb::{DesignRules, DrcViolationKind, Layer};
use foundation::json::parse_json;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn routed_board() -> EdaThermalBridgeSpec {
    let component = |name: &str, x, side| ComponentSpec {
        refdes: name.to_owned(),
        x_mm: x,
        y_mm: 15.0,
        rotation_deg: 0.0,
        side,
        body_width_mm: 4.0,
        body_depth_mm: 4.0,
        height_mm: 2.0,
        power_w: 0.125,
        pads: vec![PadSpec {
            pin: "1".into(),
            rel_x_mm: 0.0,
            rel_y_mm: 0.0,
            width_mm: 1.5,
            height_mm: 1.5,
            drill_mm: None,
            layers: None,
            shape: None,
        }],
    };
    let trace = |start, end, layer| TraceSpec {
        net: "PWR".into(),
        layer,
        points_mm: vec![[start, 15.0], [end, 15.0]],
        width_mm: 0.5,
    };
    EdaThermalBridgeSpec {
        name: "supply".into(),
        board_width_mm: 40.0,
        board_height_mm: 30.0,
        board_thickness_mm: 1.6,
        copper_oz: 1.0,
        clearance_mm: 0.2,
        min_trace_width_mm: 0.25,
        design_rules: Some(DesignRules::fab_ready()),
        mounting_holes: vec![],
        keepouts: vec![],
        components: vec![
            component("J1", 8.0, Layer::BottomCopper),
            component("U1", 32.0, Layer::TopCopper),
        ],
        nets: vec![NetSpec {
            name: "PWR".into(),
            pins: vec![("J1".into(), "1".into()), ("U1".into(), "1".into())],
            current_a: 0.25,
        }],
        traces: vec![
            trace(8.0, 20.0, Layer::BottomCopper),
            trace(20.0, 32.0, Layer::TopCopper),
        ],
        vias: vec![ViaSpec {
            net: "PWR".into(),
            x_mm: 20.0,
            y_mm: 15.0,
            pad_diameter_mm: 0.8,
            drill_mm: 0.4,
        }],
        enclosure: EnclosureSpec {
            wall_clearance_mm: 2.0,
            top_clearance_mm: 10.0,
            bottom_clearance_mm: 5.0,
            standoff_clearance_mm: 2.0,
        },
        thermal: ThermalSpec {
            ambient_c: 25.0,
            convection_w_m2k: 15.0,
            board_conductivity_w_mk: 0.8,
            mount_conductance_w_k: 0.0,
            max_component_temp_c: 105.0,
            max_trace_rise_c: 20.0,
            grid_nx: 20,
            grid_ny: 15,
        },
    }
}

fn check_outputs(spec: &EdaThermalBridgeSpec, report: &EdaThermalBridgeReport, db: &AssetDb) {
    assert_eq!(report.artifacts.len(), 7);
    for art in &report.artifacts {
        let bytes = fs::read(&art.path).unwrap();
        let record = db.get_by_uri(&art.uri).unwrap();
        assert_eq!(record.id, art.asset_id);
        assert_eq!(record.metadata["role"], art.role);
        assert_eq!(record.metadata["sha256"], art.sha256);
        assert_eq!(sha256_hex(&bytes), art.sha256);
        assert!(bytes == record.payload.as_slice());
    }
    let read = |role| {
        parse_json(&fs::read_to_string(&report.artifact(role).unwrap().path).unwrap()).unwrap()
    };
    let board = read("board");
    let vias = board.get("vias").unwrap().as_array().unwrap();
    assert_eq!(vias.len(), 1);
    assert_eq!(
        vias[0].get("drill").unwrap().as_f64(),
        Some(spec.vias[0].drill_mm)
    );
    let current = board.get("nets").unwrap().as_array().unwrap()[0]
        .get("current_a")
        .unwrap()
        .as_f64();
    assert_eq!(current, Some(spec.nets[0].current_a));
    assert!(
        report
            .trace_ampacity
            .iter()
            .all(|a| Some(a.current_a) == current)
    );
    let checks = read("drc");
    let drc = checks.get("drc").unwrap();
    let undersized = spec.vias[0].drill_mm < spec.design_rules.as_ref().unwrap().min_drill_mm;
    assert_eq!(
        report.drc.count(DrcViolationKind::DrillSize),
        usize::from(undersized)
    );
    assert_eq!(drc.get("passed").unwrap().as_bool(), Some(!undersized));
    assert_eq!(report.drc.passed, !undersized);
    assert_eq!(
        drc.get("violations")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.get("kind").unwrap().as_str() == Some("drill_size")),
        undersized
    );
    let power = read("hotspots_json");
    let power = power.get("power_w").unwrap();
    assert_eq!(
        power.get("components").unwrap().as_f64(),
        Some(spec.components.iter().map(|c| c.power_w).sum())
    );
    assert_eq!(
        power.get("total").unwrap().as_f64(),
        Some(report.thermal.total_power_w)
    );
    assert_eq!(
        read("manifest")
            .get("artifacts")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        6
    );
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn exercise(block: impl FnOnce(&Path, &mut dyn FnMut())) {
    let root = Scratch(scratch::create_dir(
        env!("CARGO_TARGET_TMPDIR"),
        "pcb-rollback",
    ));
    let out = root.0.join("published");
    let mut spec = routed_board();
    let mut db = AssetDb::new();
    let note = db.upsert(
        "notes://draft",
        AssetKind::Generic,
        b"user".to_vec(),
        Default::default(),
    );
    let first = run_eda_cad_thermal_bridge(&spec, &out, &mut db).unwrap();
    check_outputs(&spec, &first, &db);
    let original = spec.clone();
    let last = &first.artifact("manifest").unwrap().path;
    let path = last.with_file_name("notes");
    fs::write(&path, b"keep").unwrap();
    let events = db.subscribe("rollback", None);
    let before = db.clone();
    spec.vias[0].drill_mm = 0.2;
    spec.nets[0].current_a = 0.5;
    spec.components[1].power_w = 0.375;
    let mut denied = false;
    block(last, &mut || {
        let result = run_eda_cad_thermal_bridge(&spec, &out, &mut db);
        assert!(matches!(result, Err(EdaThermalBridgeError::Io { .. })));
        denied = true;
    });
    assert!(denied);
    assert!(db.records().eq(before.records()));
    for record in before.records() {
        assert_eq!(db.dependencies(record.id), before.dependencies(record.id));
    }
    assert!(db.drain_events(events).is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"keep");
    check_outputs(&original, &first, &db);
    let retry = run_eda_cad_thermal_bridge(&spec, &out, &mut db).unwrap();
    check_outputs(&spec, &retry, &db);
    assert_ne!(retry.drc.passed, first.drc.passed);
    assert_ne!(retry.thermal.total_power_w, first.thermal.total_power_w);
    assert_eq!(db.get(note), before.get(note));
    assert!(!db.drain_events(events).is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"keep");
    assert!(
        !fs::read_dir(&out).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("."))
    );
    let mut clean_db = AssetDb::new();
    let clean =
        run_eda_cad_thermal_bridge(&spec, &root.0.join("independent"), &mut clean_db).unwrap();
    check_outputs(&spec, &clean, &clean_db);
    assert_eq!(retry.board, clean.board);
    assert_eq!(retry.drc, clean.drc);
    assert_eq!(retry.thermal, clean.thermal);
    assert_eq!(retry.trace_ampacity, clean.trace_ampacity);
    for art in retry.artifacts {
        assert_eq!(art.sha256, clean.artifact(art.role).unwrap().sha256);
    }
}
#[test]
fn occupied_last_member_keeps_the_prior_set_and_retries() {
    exercise(|last, update| {
        let held = last.with_extension("held");
        fs::rename(last, &held).unwrap();
        fs::create_dir(last).unwrap();
        let other = last.join("unrelated");
        fs::write(&other, b"keep").unwrap();
        update();
        assert_eq!(fs::read(&other).unwrap(), b"keep");
        fs::rename(last, last.with_extension("foreign")).unwrap();
        fs::rename(held, last).unwrap();
    });
}
#[cfg(unix)]
#[test]
fn read_only_output_refuses_update_and_retries() {
    use std::os::unix::fs::PermissionsExt;
    exercise(|last, update| {
        let output = last.parent().unwrap();
        let permissions = output.metadata().unwrap().permissions();
        fs::set_permissions(output, fs::Permissions::from_mode(0o555)).unwrap();
        update();
        fs::set_permissions(output, permissions).unwrap();
    });
}
#[cfg(windows)]
#[test]
fn in_use_final_member_rolls_back_the_earlier_installs_and_retries() {
    use std::os::windows::fs::OpenOptionsExt;
    exercise(|last, update| {
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(last)
            .unwrap();
        update();
        drop(open);
    });
}
