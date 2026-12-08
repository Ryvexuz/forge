//! Node 3.6 `node36_check` acceptance runner (`--case graph|asset|safety|reuse-human`).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::{self, Command};

use procedural_geometry::api::{AutomationCmd, AutomationReply, AutomationSession};
use procedural_geometry::asset::{ProceduralAsset, build_default_building_asset};
use procedural_geometry::attribute::{ScriptError, apply_face_attribute_script};
use procedural_geometry::config::{
    ConfigError, ProceduralConfig, find_broadsword_scratch_dir, write_scratch_artifact,
};
use procedural_geometry::graph::{GraphValue, NodeOp, PortKind, ProceduralGraph};
use procedural_geometry::mesh::{format_obj_and_attrs, make_box, oracle_stacked_building, validate_watertight};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_graph(cfg: &ProceduralConfig) {
    let mut g = ProceduralGraph::new();
    let w = g.add_node(NodeOp::ParamFloat { name: "width".into(), value: 4.0 }, cfg).unwrap();
    let f = g.add_node(NodeOp::ParamInt { name: "floors".into(), value: 3 }, cfg).unwrap();
    let m = g.add_node(NodeOp::ParamTag { name: "mat".into(), value: "concrete".into() }, cfg).unwrap();
    let b = g.add_node(NodeOp::BoxPrimitive { floor_height: 3.0 }, cfg).unwrap();
    let r = g.add_node(NodeOp::RepeatY { step_y: 3.0 }, cfg).unwrap();
    let a = g
        .add_node(
            NodeOp::FaceAttrScript {
                script: "if floor == 0 then \"lobby\" else \"office\"".into(),
            },
            cfg,
        )
        .unwrap();
    let sib_w = g.add_node(NodeOp::ParamFloat { name: "sib_w".into(), value: 2.0 }, cfg).unwrap();
    let sib_b = g.add_node(NodeOp::BoxPrimitive { floor_height: 1.5 }, cfg).unwrap();
    let root = g.add_node(NodeOp::Merge, cfg).unwrap();

    g.connect(w, b, "width", PortKind::Float, cfg).unwrap();
    g.connect(m, b, "material", PortKind::Tag, cfg).unwrap();
    g.connect(b, r, "mesh", PortKind::Mesh, cfg).unwrap();
    g.connect(f, r, "floors", PortKind::Int, cfg).unwrap();
    g.connect(r, a, "mesh", PortKind::Mesh, cfg).unwrap();
    g.connect(w, a, "width", PortKind::Float, cfg).unwrap();
    g.connect(f, a, "floors", PortKind::Int, cfg).unwrap();
    g.connect(sib_w, sib_b, "width", PortKind::Float, cfg).unwrap();
    g.connect(m, sib_b, "material", PortKind::Tag, cfg).unwrap();
    g.connect(a, root, "a", PortKind::Mesh, cfg).unwrap();
    g.connect(sib_b, root, "b", PortKind::Mesh, cfg).unwrap();

    let (_, first_eval) = g.evaluate(root, cfg).unwrap();
    g.set_float(w, 8.0, cfg).unwrap();
    let (val, dirty_eval) = g.evaluate(root, cfg).unwrap();
    let dirty_set: BTreeSet<u64> = dirty_eval.iter().copied().collect();
    assert!(!dirty_set.contains(&sib_b));
    let GraphValue::Mesh(mesh) = val else { unreachable!() };
    let boxes = validate_watertight(&mesh).unwrap();
    assert_eq!(boxes, 4);
    println!("case=graph first_eval={} dirty_eval={} boxes={}", first_eval.len(), dirty_eval.len(), boxes);
    println!("NODE36 graph PASS");
}

fn worker_reload(asset_path: &str, cfg: &ProceduralConfig) {
    let asset = ProceduralAsset::load_file(PathBuf::from(asset_path).as_path(), cfg).unwrap();
    let mut inst_default = asset.instantiate(cfg).unwrap();
    let mut inst_custom = asset.instantiate(cfg).unwrap();
    inst_custom.set_width(7.5, cfg).unwrap();
    inst_custom.set_floors(5, cfg).unwrap();
    inst_custom.set_material_tag("glass_steel").unwrap();

    let (m_def, _) = inst_default.evaluate_mesh(cfg).unwrap();
    let (m_cus, _) = inst_custom.evaluate_mesh(cfg).unwrap();
    let ora_def = oracle_stacked_building(4, 1, 3, 1, 3);
    let ora_cus = oracle_stacked_building(15, 2, 3, 1, 5);
    assert_eq!(m_def.positions, ora_def.positions);
    assert_eq!(m_cus.positions, ora_cus.positions);
    assert_eq!(m_def.face_materials[0], "concrete");
    assert_eq!(m_cus.face_materials[0], "glass_steel");
    println!(
        "worker_reload: ok default_v={} custom_v={} params={}",
        m_def.positions.len(),
        m_cus.positions.len(),
        asset.params.len()
    );
}

fn run_asset(cfg: &ProceduralConfig, scratch: &std::path::Path) {
    let asset = build_default_building_asset(cfg).unwrap();
    let asset_path = write_scratch_artifact(
        scratch,
        &cfg.artifact_subdir,
        "stacked_building.pg_asset",
        asset.serialize().as_bytes(),
    )
    .unwrap();
    let exe = std::env::current_exe().expect("current_exe");
    let out = Command::new(exe)
        .arg("--worker-reload")
        .arg(&asset_path)
        .output()
        .expect("spawn fresh reload worker");
    if !out.status.success() {
        eprintln!("worker failed: {}", String::from_utf8_lossy(&out.stderr));
        process::exit(1);
    }
    print!("{}", String::from_utf8_lossy(&out.stdout));
    println!("NODE36 asset PASS");
}

fn run_safety(cfg: &ProceduralConfig) {
    let mut sess = AutomationSession::default();
    let _ = sess.execute(AutomationCmd::CreateDefaultBuilding, cfg).unwrap();
    let Ok(AutomationReply::Evaluated { mesh: before, .. }) = sess.execute(AutomationCmd::Evaluate, cfg) else {
        unreachable!();
    };
    assert!(sess.execute(AutomationCmd::SetWidth(-5.0), cfg).is_err());
    assert!(sess.execute(AutomationCmd::SetFloors(0), cfg).is_err());
    assert_eq!(ProceduralConfig::from_bytes(b"a=1\ra=2\n"), Err(ConfigError::BareCarriageReturn));
    let bx = make_box(2.0, 3.0, 2.0, 0.0, 0, "steel", cfg).unwrap();
    assert!(matches!(
        apply_face_attribute_script(&bx, "while floor < 3", 2.0, 1, cfg),
        Err(ScriptError::ForbiddenCapability(_))
    ));
    let Ok(AutomationReply::Evaluated { mesh: after, .. }) = sess.execute(AutomationCmd::Evaluate, cfg) else {
        unreachable!();
    };
    assert_eq!(before, after);
    println!("case=safety state_preserved=true hostile_cases_rejected=true");
    println!("NODE36 safety PASS");
}

fn run_reuse_human(cfg: &ProceduralConfig, scratch: &std::path::Path) {
    let asset = build_default_building_asset(cfg).unwrap();
    let mut def_inst = asset.instantiate(cfg).unwrap();
    let mut var_inst = asset.instantiate(cfg).unwrap();
    var_inst.set_width(7.5, cfg).unwrap();
    var_inst.set_floors(5, cfg).unwrap();
    var_inst.set_material_tag("brick_steel").unwrap();

    let (m_def, _) = def_inst.evaluate_mesh(cfg).unwrap();
    let (m_var, _) = var_inst.evaluate_mesh(cfg).unwrap();
    let (obj_def, attrs_def) = format_obj_and_attrs(&m_def);
    let (obj_var, attrs_var) = format_obj_and_attrs(&m_var);
    write_scratch_artifact(scratch, &cfg.artifact_subdir, "building_default.obj", obj_def.as_bytes()).unwrap();
    write_scratch_artifact(scratch, &cfg.artifact_subdir, "building_default_attrs.txt", attrs_def.as_bytes()).unwrap();
    write_scratch_artifact(scratch, &cfg.artifact_subdir, "building_variant.obj", obj_var.as_bytes()).unwrap();
    write_scratch_artifact(scratch, &cfg.artifact_subdir, "building_variant_attrs.txt", attrs_var.as_bytes()).unwrap();
    eprintln!(
        "NODE36 reuse-human: artifacts staged under {}/{}, awaiting Lazlo visual/reuse approval",
        scratch.display(),
        cfg.artifact_subdir
    );
    process::exit(1);
}

fn main() {
    let crate_dir = crate_dir();
    let cfg = ProceduralConfig::load_from_crate_dir(&crate_dir).expect("load broadsword.toml");
    let scratch = find_broadsword_scratch_dir(&crate_dir).expect("find scratch");
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--worker-reload" {
        worker_reload(&args[2], &cfg);
        return;
    }
    if args.len() == 3 && args[1] == "--case" {
        match args[2].as_str() {
            "graph" => run_graph(&cfg),
            "asset" => run_asset(&cfg, &scratch),
            "safety" => run_safety(&cfg),
            "reuse-human" => run_reuse_human(&cfg, &scratch),
            other => {
                eprintln!("unknown --case `{other}`");
                process::exit(2);
            }
        }
    } else {
        eprintln!("usage: node36_check --case <graph|asset|safety|reuse-human>");
        process::exit(2);
    }
}
