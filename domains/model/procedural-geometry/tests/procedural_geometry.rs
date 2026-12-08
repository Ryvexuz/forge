use std::collections::BTreeSet;
use std::path::PathBuf;

use procedural_geometry::api::{AutomationCmd, AutomationReply, AutomationSession};
use procedural_geometry::asset::{AssetError, ProceduralAsset, build_default_building_asset};
use procedural_geometry::attribute::{ScriptError, apply_face_attribute_script};
use procedural_geometry::config::{ConfigError, ProceduralConfig};
use procedural_geometry::graph::{GraphError, GraphValue, NodeOp, PortKind, ProceduralGraph};
use procedural_geometry::mesh::{make_box, oracle_stacked_building, validate_watertight};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn graph_ops_dirty_eval_and_attribute_script() {
    let cfg = ProceduralConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut g = ProceduralGraph::new();

    let n_w = g.add_node(NodeOp::ParamFloat { name: "width".into(), value: 4.0 }, &cfg).unwrap();
    let n_f = g.add_node(NodeOp::ParamInt { name: "floors".into(), value: 3 }, &cfg).unwrap();
    let n_m = g.add_node(NodeOp::ParamTag { name: "mat".into(), value: "concrete".into() }, &cfg).unwrap();
    let n_box = g.add_node(NodeOp::BoxPrimitive { floor_height: 3.0 }, &cfg).unwrap();
    let n_rep = g.add_node(NodeOp::RepeatY { step_y: 3.0 }, &cfg).unwrap();
    let n_attr = g
        .add_node(
            NodeOp::FaceAttrScript {
                script: "if floor == 0 then \"lobby\" else \"office\"".into(),
            },
            &cfg,
        )
        .unwrap();

    // Unchanged sibling branch (does not depend on `width`)
    let sib_w = g.add_node(NodeOp::ParamFloat { name: "sib_w".into(), value: 2.0 }, &cfg).unwrap();
    let sib_box = g.add_node(NodeOp::BoxPrimitive { floor_height: 1.5 }, &cfg).unwrap();
    let sib_tr = g.add_node(NodeOp::Transform { delta: [20.0, 0.0, 0.0] }, &cfg).unwrap();
    let root = g.add_node(NodeOp::Merge, &cfg).unwrap();

    g.connect(n_w, n_box, "width", PortKind::Float, &cfg).unwrap();
    g.connect(n_m, n_box, "material", PortKind::Tag, &cfg).unwrap();
    g.connect(n_box, n_rep, "mesh", PortKind::Mesh, &cfg).unwrap();
    g.connect(n_f, n_rep, "floors", PortKind::Int, &cfg).unwrap();
    g.connect(n_rep, n_attr, "mesh", PortKind::Mesh, &cfg).unwrap();
    g.connect(n_w, n_attr, "width", PortKind::Float, &cfg).unwrap();
    g.connect(n_f, n_attr, "floors", PortKind::Int, &cfg).unwrap();

    g.connect(sib_w, sib_box, "width", PortKind::Float, &cfg).unwrap();
    g.connect(n_m, sib_box, "material", PortKind::Tag, &cfg).unwrap();
    g.connect(sib_box, sib_tr, "mesh", PortKind::Mesh, &cfg).unwrap();

    g.connect(n_attr, root, "a", PortKind::Mesh, &cfg).unwrap();
    g.connect(sib_tr, root, "b", PortKind::Mesh, &cfg).unwrap();

    // Cycle rejection & type-mismatch rejection:
    assert_eq!(
        g.connect(n_attr, n_box, "width", PortKind::Float, &cfg),
        Err(GraphError::TypeMismatch { expected: PortKind::Float, got: PortKind::Mesh })
    );
    assert_eq!(
        g.connect(n_attr, n_box, "mesh", PortKind::Mesh, &cfg),
        Err(GraphError::CycleDetected)
    );

    // First evaluate computes all 10 nodes
    let (v1, eval1) = g.evaluate(root, &cfg).unwrap();
    assert_eq!(eval1.len(), 10);
    let GraphValue::Mesh(m1) = v1 else { panic!("expected mesh"); };
    assert_eq!(validate_watertight(&m1).unwrap(), 4);
    assert_eq!(m1.face_tags[0], "lobby");
    assert_eq!(m1.face_tags[6], "office");

    // Mutate `width` -> unchanged sibling branch (`sib_w`, `sib_box`, `sib_tr`, `n_f`, `n_m`) MUST NOT re-evaluate!
    g.set_float(n_w, 6.0, &cfg).unwrap();
    let (v2, eval2) = g.evaluate(root, &cfg).unwrap();
    let eval2_set: BTreeSet<u64> = eval2.into_iter().collect();
    assert!(eval2_set.contains(&n_w));
    assert!(eval2_set.contains(&n_box));
    assert!(eval2_set.contains(&n_rep));
    assert!(eval2_set.contains(&n_attr));
    assert!(eval2_set.contains(&root));
    assert!(!eval2_set.contains(&sib_box), "sibling box re-evaluated unexpectedly!");
    assert!(!eval2_set.contains(&sib_tr), "sibling transform re-evaluated unexpectedly!");
    let GraphValue::Mesh(m2) = v2 else { panic!("expected mesh"); };
    assert!((m2.positions[1][0] - 3.0).abs() < 1e-12);
}

#[test]
fn asset_instances_isolated_and_match_oracle() {
    let cfg = ProceduralConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let asset = build_default_building_asset(&cfg).unwrap();
    let serialized = asset.serialize();
    let reloaded = ProceduralAsset::deserialize(serialized.as_bytes(), &cfg).unwrap();
    assert_eq!(asset, reloaded);

    let mut inst_a = reloaded.instantiate(&cfg).unwrap();
    let mut inst_b = reloaded.instantiate(&cfg).unwrap();
    inst_b.set_width(7.5, &cfg).unwrap();
    inst_b.set_floors(5, &cfg).unwrap();
    inst_b.set_material_tag("glass_steel").unwrap();

    let (mesh_a, _) = inst_a.evaluate_mesh(&cfg).unwrap();
    let (mesh_b, _) = inst_b.evaluate_mesh(&cfg).unwrap();

    // Independent exact rational oracle check on both instances:
    let ora_a = oracle_stacked_building(4, 1, 3, 1, 3);
    assert_eq!(mesh_a.positions.len(), ora_a.vertex_count);
    assert_eq!(mesh_a.faces.len(), ora_a.face_count);
    assert_eq!(mesh_a.positions, ora_a.positions);

    let ora_b = oracle_stacked_building(15, 2, 3, 1, 5);
    assert_eq!(mesh_b.positions.len(), ora_b.vertex_count);
    assert_eq!(mesh_b.faces.len(), ora_b.face_count);
    for (p, q) in mesh_b.positions.iter().zip(&ora_b.positions) {
        for c in 0..3 {
            assert!((p[c] - q[c]).abs() <= cfg.transform_atol + cfg.transform_rtol * q[c].abs());
        }
    }
    assert_eq!(mesh_a.face_materials[0], "concrete");
    assert_eq!(mesh_b.face_materials[0], "glass_steel");
}

#[test]
fn automation_parity_and_hostile_rejections() {
    let cfg = ProceduralConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut sess = AutomationSession::default();
    assert!(matches!(
        sess.execute(AutomationCmd::CreateDefaultBuilding, &cfg),
        Ok(AutomationReply::Created { .. })
    ));

    // Snapshot valid state before injecting hostile inputs:
    let Ok(AutomationReply::Evaluated { mesh: before, .. }) = sess.execute(AutomationCmd::Evaluate, &cfg) else {
        panic!("expected evaluated");
    };
    assert!(sess.execute(AutomationCmd::SetWidth(f64::NAN), &cfg).is_err());
    assert!(sess.execute(AutomationCmd::SetFloors(999), &cfg).is_err());
    assert!(sess.execute(AutomationCmd::SetMaterialTag("../bad".into()), &cfg).is_err());
    let Ok(AutomationReply::Evaluated { mesh: after, .. }) = sess.execute(AutomationCmd::Evaluate, &cfg) else {
        panic!("expected evaluated");
    };
    assert_eq!(before, after, "failed automation commands mutated prior state");

    // Hostile asset & script rejections:
    assert_eq!(
        ProceduralConfig::from_bytes(b""),
        Err(ConfigError::EmptyInput)
    );
    assert!(matches!(
        ProceduralAsset::deserialize(b"schema=pg_asset_v999\nasset_id=x\n", &cfg),
        Err(AssetError::UnknownSchema(_))
    ));
    let dup_asset = "schema=pg_asset_v1\nschema=pg_asset_v1\n";
    assert!(matches!(
        ProceduralAsset::deserialize(dup_asset.as_bytes(), &cfg),
        Err(AssetError::DuplicateField(_))
    ));

    // Script security & fuel checks:
    let bx = make_box(2.0, 3.0, 2.0, 0.0, 0, "steel", &cfg).unwrap();
    assert!(matches!(
        apply_face_attribute_script(&bx, "std::fs::read(\"x\")", 2.0, 1, &cfg),
        Err(ScriptError::ForbiddenCapability(_))
    ));
    let mut low_fuel_cfg = cfg.clone();
    low_fuel_cfg.max_script_fuel = 4;
    assert_eq!(
        apply_face_attribute_script(&bx, "if floor == 0 then 1 + 2 else 3", 2.0, 1, &low_fuel_cfg),
        Err(ScriptError::FuelExceeded)
    );
}
