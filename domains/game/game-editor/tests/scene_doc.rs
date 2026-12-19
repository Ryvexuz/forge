use std::collections::BTreeMap;

use asset_db::AssetId;
use game_editor::{
    PrefabTemplate, SCENE_DOC_MAX_BYTES, SceneDocError, SceneEditor, ScriptGraph, ScriptOp,
    ScriptRule, VfxEmitterSpec,
};
use live_link::level::{LevelBiome, SculptStamp};

/// A scene exercising every persisted field.
fn full_scene() -> SceneEditor {
    let mut ed = SceneEditor::new();
    ed.set_biome(LevelBiome::Volcanic);
    ed.add_sculpt_stamp(SculptStamp {
        center: [1.5, 0.0, -2.25],
        radius: 3.0,
        delta_y: -0.4,
    });

    let mut tpl_props = BTreeMap::new();
    tpl_props.insert("kind".to_string(), "drone".to_string());
    tpl_props.insert("speed".to_string(), "4.2".to_string());
    tpl_props.insert(
        "note".to_string(),
        "two words, 100% odd\tchars ✓".to_string(),
    );
    tpl_props.insert("empty".to_string(), String::new());
    tpl_props.insert("dash".to_string(), "-".to_string());
    ed.register_prefab(PrefabTemplate {
        id: "drone_tpl".into(),
        default_mass_kg: 7.5,
        props: tpl_props,
    });

    let root = ed.create_node("root", None, [1.0, 2.0, 3.0], 12.0);
    let child = ed.create_node("child arm", Some(root), [0.1, -0.2, 0.3], 1.0 / 3.0);
    let grandchild = ed.create_node("tip", Some(child), [0.0, 1.0, 0.0], 0.5);
    {
        let n = ed.nodes.get_mut(&root).unwrap();
        n.rot_euler = [0.1, std::f64::consts::FRAC_PI_3, -0.7];
        n.scale = [2.0, 0.5, 1.25];
        n.restitution = 0.61;
        n.asset_id = Some(AssetId(0xDEAD_BEEF));
    }
    {
        let n = ed.nodes.get_mut(&child).unwrap();
        n.rot_euler = [-0.3, 0.2, 1e-9];
        n.scale = [1.0, 3.0, 1.0];
    }
    let drone = ed
        .instantiate_prefab("drone_tpl", "drone-1", [5.0, 0.0, -1.0])
        .unwrap();
    ed.reparent_node(drone, Some(grandchild)).unwrap();
    ed.set_instance_override(drone, "speed", "9.5").unwrap();
    ed.set_instance_override(drone, "extra key", "x=y").unwrap();
    let _loose = ed.create_node("loose", None, [-0.0, 1e300, -4.75], 99.0);

    let mut graph = ScriptGraph::default();
    let a = graph.add_node(ScriptOp::Param("player dist".into()));
    let b = graph.add_node(ScriptOp::Const(0.125));
    let m = graph.add_node(ScriptOp::Mul(a, b));
    let c = graph.add_node(ScriptOp::Const(1.0));
    let s = graph.add_node(ScriptOp::Add(m, c));
    let out = graph.add_node(ScriptOp::Clamp {
        src: s,
        min: -1.5,
        max: 2.0,
    });
    ed.add_script_rule(ScriptRule {
        name: "alarm".into(),
        graph,
        output: out,
    })
    .unwrap();
    ed.add_vfx_emitter(VfxEmitterSpec {
        name: "sparks".into(),
        origin: [1.0, 2.0, -3.0],
        emit_rate_hz: 24.0,
        particle_life_s: 1.5,
        initial_vel: [0.0, 4.0, 0.25],
    })
    .unwrap();
    ed
}

fn small_scene() -> SceneEditor {
    let mut ed = SceneEditor::new();
    let a = ed.create_node("alpha", None, [1.0, 0.0, 0.0], 2.0);
    ed.create_node("beta", Some(a), [0.0, 1.0, 0.0], 3.0);
    ed
}

#[test]
fn save_load_save_is_byte_identical_and_lossless() {
    let original = full_scene();
    let text = original.save_scene_text();
    assert!(text.starts_with("BSSCENE 1\n"));
    assert!(text.ends_with("end\n"));

    let mut loaded = SceneEditor::new();
    let report = loaded.load_scene_text(&text).expect("load full scene");
    assert_eq!(report.nodes, original.nodes.len());
    assert_eq!(report.prefabs, 1);
    assert_eq!(report.script_rules, 1);
    assert_eq!(report.vfx_emitters, 1);
    assert_eq!(report.sculpt_stamps, 1);
    assert_eq!(report.next_id, original.nodes.keys().max().unwrap() + 1);

    assert_eq!(loaded.save_scene_text(), text);
    assert_eq!(loaded.nodes, original.nodes);
    assert_eq!(loaded.prefabs, original.prefabs);
    assert_eq!(loaded.script_rules, original.script_rules);
    assert_eq!(loaded.vfx_emitters, original.vfx_emitters);
    assert_eq!(loaded.sculpt_stamps, original.sculpt_stamps);
    assert_eq!(loaded.biome, original.biome);
}

#[test]
fn loaded_scene_matches_world_positions_and_digest() {
    let original = full_scene();
    let mut loaded = SceneEditor::new();
    loaded.load_scene_text(&original.save_scene_text()).unwrap();
    assert_eq!(loaded.authored_digest(), original.authored_digest());
    for &id in original.nodes.keys() {
        let a = original.world_position(id).unwrap();
        let b = loaded.world_position(id).unwrap();
        assert_eq!(a.map(f64::to_bits), b.map(f64::to_bits), "node {id}");
    }
    // The loaded scene keeps working as a prefab instance.
    let drone = *loaded
        .nodes
        .iter()
        .find(|(_, n)| n.name == "drone-1")
        .unwrap()
        .0;
    assert_eq!(
        loaded
            .update_prefab_prop("drone_tpl", "speed", "1.0")
            .unwrap(),
        0
    );
    assert_eq!(loaded.nodes[&drone].props["speed"], "9.5");
    assert_eq!(
        loaded
            .update_prefab_prop("drone_tpl", "kind", "prop")
            .unwrap(),
        1
    );
    // Fresh ids continue after the loaded maximum.
    let fresh = loaded.create_node("new", None, [0.0; 3], 1.0);
    assert_eq!(fresh, original.nodes.keys().max().unwrap() + 1);
}

fn assert_rejected(doc: &str, what: &str) -> SceneDocError {
    let mut ed = full_scene();
    let before = ed.save_scene_text();
    let digest = ed.authored_digest();
    let err = ed
        .load_scene_text(doc)
        .expect_err(&format!("{what} must be rejected"));
    assert_eq!(ed.save_scene_text(), before, "{what} changed the scene");
    assert_eq!(ed.authored_digest(), digest);
    // The failed load did not add an undo step: one undo reverts the last real edit.
    let fresh = ed.create_node("probe", None, [0.0; 3], 1.0);
    assert!(ed.undo());
    assert!(!ed.nodes.contains_key(&fresh));
    assert_eq!(ed.save_scene_text(), before);
    err
}

fn replace_line(text: &str, starts: &str, new_line: &str) -> String {
    let mut done = false;
    let mut out = String::new();
    for line in text.lines() {
        if !done && line.starts_with(starts) {
            out.push_str(new_line);
            done = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    assert!(done, "no line starting with {starts}");
    out
}

#[test]
fn rejects_cycle() {
    let doc = "BSSCENE 1\nbiome alpine\n\
node 1 2 a 0.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 1.0 0.25 - -\n\
node 2 1 b 0.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 1.0 0.25 - -\nend\n";
    let err = assert_rejected(doc, "cycle");
    assert!(err.to_string().contains("cycle"), "{err}");
}

#[test]
fn rejects_dangling_parent() {
    let doc = "BSSCENE 1\n\
node 1 9 a 0.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 1.0 0.25 - -\nend\n";
    let err = assert_rejected(doc, "dangling parent");
    assert!(err.to_string().contains("dangling"), "{err}");
}

#[test]
fn rejects_duplicate_id() {
    let doc = "BSSCENE 1\n\
node 1 - a 0.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 1.0 0.25 - -\n\
node 1 - b 0.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 1.0 0.25 - -\nend\n";
    let err = assert_rejected(doc, "duplicate id");
    assert!(
        matches!(err, SceneDocError::Parse { line: 3, .. }),
        "{err:?}"
    );
}

#[test]
fn rejects_nan_and_bad_mass() {
    let base = small_scene().save_scene_text();
    let nan = replace_line(
        &base,
        "node 1 ",
        "node 1 - alpha NaN 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 2.0 0.25 - -",
    );
    assert_rejected(&nan, "NaN position");
    let inf = replace_line(
        &base,
        "node 1 ",
        "node 1 - alpha 1.0 0.0 0.0 0.0 inf 0.0 1.0 1.0 1.0 2.0 0.25 - -",
    );
    assert_rejected(&inf, "infinite rotation");
    let zero_mass = replace_line(
        &base,
        "node 1 ",
        "node 1 - alpha 1.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 0.0 0.25 - -",
    );
    assert_rejected(&zero_mass, "zero mass");
}

#[test]
fn rejects_unknown_version_and_bad_header() {
    let base = small_scene().save_scene_text();
    let v2 = base.replacen("BSSCENE 1", "BSSCENE 2", 1);
    assert_eq!(
        assert_rejected(&v2, "version 2"),
        SceneDocError::UnsupportedVersion("2".into())
    );
    assert!(matches!(
        assert_rejected("", "empty document"),
        SceneDocError::BadHeader(_)
    ));
    assert!(matches!(
        assert_rejected(&base.replacen("BSSCENE", "NOTSCENE", 1), "bad magic"),
        SceneDocError::BadHeader(_)
    ));
}

#[test]
fn rejects_oversize_document() {
    let base = small_scene().save_scene_text();
    let mut doc = base.trim_end_matches("end\n").to_string();
    let filler = "prop 1 k v\n";
    while doc.len() <= SCENE_DOC_MAX_BYTES {
        doc.push_str(filler);
    }
    doc.push_str("end\n");
    assert!(matches!(
        assert_rejected(&doc, "oversize"),
        SceneDocError::TooLarge { .. }
    ));
}

#[test]
fn rejects_truncated_records() {
    let text = full_scene().save_scene_text();
    // A record cut mid-line.
    let node_line = text.lines().find(|l| l.starts_with("node ")).unwrap();
    let cut: Vec<&str> = node_line.split(' ').take(9).collect();
    let truncated = replace_line(&text, "node ", &cut.join(" "));
    assert!(matches!(
        assert_rejected(&truncated, "truncated record"),
        SceneDocError::Parse { .. }
    ));
    // A document cut on a line boundary (no `end` trailer).
    let cut_at = text.find("\nrule ").unwrap() + 1;
    assert!(matches!(
        assert_rejected(&text[..cut_at], "truncated document"),
        SceneDocError::Invalid(_)
    ));
    // Every strict prefix of the document is rejected.
    for len in (0..text.len()).filter(|&l| text.is_char_boundary(l)) {
        let mut ed = SceneEditor::new();
        assert!(
            ed.load_scene_text(&text[..len]).is_err(),
            "prefix of length {len} accepted"
        );
        assert!(ed.nodes.is_empty());
    }
}

#[test]
fn rejects_unsafe_tokens() {
    let base = small_scene().save_scene_text();
    let comma = replace_line(
        &base,
        "node 1 ",
        "node 1 - al,pha 1.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 2.0 0.25 - -",
    );
    assert_rejected(&comma, "comma in name");
    let newline = replace_line(
        &base,
        "node 1 ",
        "node 1 - al%0Apha 1.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 2.0 0.25 - -",
    );
    assert_rejected(&newline, "escaped newline in name");
    let empty = replace_line(
        &base,
        "node 1 ",
        "node 1 - % 1.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 2.0 0.25 - -",
    );
    assert_rejected(&empty, "empty name");
    let bad_escape = replace_line(
        &base,
        "node 1 ",
        "node 1 - al%ZZpha 1.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 2.0 0.25 - -",
    );
    assert_rejected(&bad_escape, "bad escape");
    let rule = base.replacen("end\n", "rule bad,name 0 c:1.0\nend\n", 1);
    assert_rejected(&rule, "unsafe rule name");
    let vfx = base.replacen(
        "end\n",
        "vfx sparks 0.0 99.0 0.0 1.0 1.0 0.0 0.0 0.0\nend\n",
        1,
    );
    assert_rejected(&vfx, "out-of-range VFX origin");
}

#[test]
fn rejects_invalid_overrides() {
    let base = small_scene().save_scene_text();
    let no_prefab = base.replacen("end\n", "prop 1 speed 2\noverride 1 speed\nend\n", 1);
    assert_rejected(&no_prefab, "override without prefab");

    let mut ed = SceneEditor::new();
    ed.register_prefab(PrefabTemplate {
        id: "crate".into(),
        default_mass_kg: 4.0,
        props: BTreeMap::new(),
    });
    let id = ed.instantiate_prefab("crate", "c1", [0.0; 3]).unwrap();
    ed.set_instance_override(id, "hp", "3").unwrap();
    let good = ed.save_scene_text();
    SceneEditor::new().load_scene_text(&good).unwrap();

    let unregistered = good
        .lines()
        .filter(|l| !l.starts_with("prefab "))
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    assert_rejected(&unregistered, "override of unregistered prefab");
    let missing_prop = good
        .lines()
        .filter(|l| !l.starts_with("prop "))
        .map(|l| format!("{l}\n"))
        .collect::<String>();
    assert_rejected(&missing_prop, "override of missing prop");
}

#[test]
fn undo_after_load_restores_previous_scene_and_redo_reapplies() {
    let mut ed = small_scene();
    let before = ed.save_scene_text();
    let incoming = full_scene().save_scene_text();
    ed.load_scene_text(&incoming).unwrap();
    assert_eq!(ed.save_scene_text(), incoming);

    assert!(ed.undo());
    assert_eq!(ed.save_scene_text(), before);
    assert!(ed.prefabs.is_empty());
    assert!(ed.script_rules.is_empty());
    assert!(ed.vfx_emitters.is_empty());
    // next_id is restored too, so new ids do not collide with the restored scene.
    let fresh = ed.create_node("gamma", None, [0.0; 3], 1.0);
    assert_eq!(fresh, 3);
    assert_eq!(
        ed.save_scene_text(),
        before.replacen("end\n", &gamma_line(), 1)
    );
    assert!(ed.undo());
    assert_eq!(ed.save_scene_text(), before);
    assert!(ed.redo());
    assert!(!ed.redo(), "a new edit discards the load's redo entry");

    // Undo then redo replays the whole document.
    let mut ed = small_scene();
    ed.load_scene_text(&incoming).unwrap();
    assert!(ed.undo());
    assert_eq!(ed.save_scene_text(), before);
    assert!(ed.redo());
    assert_eq!(ed.save_scene_text(), incoming);
    assert_eq!(ed.create_node("after", None, [0.0; 3], 1.0), 6);
}

fn gamma_line() -> String {
    "node 3 - gamma 0.0 0.0 0.0 0.0 0.0 0.0 1.0 1.0 1.0 1.0 0.25 - -\nend\n".to_string()
}

#[test]
fn duplicate_subtree_keeps_shape_with_fresh_ids_and_undoes() {
    let mut ed = full_scene();
    let before = ed.save_scene_text();
    let root = *ed.nodes.iter().find(|(_, n)| n.name == "root").unwrap().0;
    let child = *ed
        .nodes
        .iter()
        .find(|(_, n)| n.name == "child arm")
        .unwrap()
        .0;
    let old_max = *ed.nodes.keys().max().unwrap();
    let subtree = ed.subtree_of(child).unwrap();
    assert_eq!(subtree.len(), 3);

    let offset = [10.0, 0.0, -2.0];
    let map = ed.duplicate_subtree(child, offset).unwrap();
    assert_eq!(map.len(), subtree.len());
    assert_eq!(map.keys().copied().collect::<Vec<_>>(), {
        let mut s = subtree.clone();
        s.sort_unstable();
        s
    });
    for (&old, &new) in &map {
        assert!(new > old_max, "id {new} is not fresh");
        let (o, n) = (&ed.nodes[&old], &ed.nodes[&new]);
        assert_eq!(n.name, o.name);
        assert_eq!(n.rot_euler, o.rot_euler);
        assert_eq!(n.scale, o.scale);
        assert_eq!(n.props, o.props);
        assert_eq!(n.overridden_keys, o.overridden_keys);
        assert_eq!(n.prefab_id, o.prefab_id);
        if old == child {
            assert_eq!(n.parent, Some(root));
            assert_eq!(n.pos, [o.pos[0] + 10.0, o.pos[1], o.pos[2] - 2.0]);
        } else {
            assert_eq!(n.parent, o.parent.map(|p| map[&p]));
            assert_eq!(n.pos, o.pos);
        }
    }
    // The copy is the original subtree translated in the root's parent frame.
    let (ow, nw) = (
        ed.world_position(child).unwrap(),
        ed.world_position(map[&child]).unwrap(),
    );
    let (pw, ppw) = (
        ed.world_position(subtree[2]).unwrap(),
        ed.world_position(map[&subtree[2]]).unwrap(),
    );
    for axis in 0..3 {
        assert!(((nw[axis] - ow[axis]) - (ppw[axis] - pw[axis])).abs() < 1e-9);
    }
    ed.validate_hierarchy().unwrap();
    assert_eq!(ed.subtree_of(map[&child]).unwrap().len(), 3);

    // The duplicate survives a save/load round trip.
    let text = ed.save_scene_text();
    let mut reloaded = SceneEditor::new();
    reloaded.load_scene_text(&text).unwrap();
    assert_eq!(reloaded.save_scene_text(), text);

    assert!(ed.undo());
    assert_eq!(ed.save_scene_text(), before);
    assert!(ed.duplicate_subtree(9999, [0.0; 3]).is_err());
    assert!(ed.duplicate_subtree(root, [f64::NAN, 0.0, 0.0]).is_err());
    assert_eq!(ed.save_scene_text(), before);
}

#[test]
fn duplicate_root_level_node_stays_at_root() {
    let mut ed = small_scene();
    let map = ed.duplicate_subtree(1, [0.0, 0.0, 5.0]).unwrap();
    assert_eq!(map, BTreeMap::from([(1, 3), (2, 4)]));
    assert_eq!(ed.nodes[&3].parent, None);
    assert_eq!(ed.nodes[&3].pos, [1.0, 0.0, 5.0]);
    assert_eq!(ed.nodes[&4].parent, Some(3));
    assert_eq!(ed.create_node("next", None, [0.0; 3], 1.0), 5);
}

#[test]
fn snap_to_grid_is_exact_and_undoable() {
    let mut ed = SceneEditor::new();
    let cell = 0.25;
    let on_grid = ed.create_node("on", None, [3.0 * cell, -7.0 * cell, 40.0 * cell], 1.0);
    let off_grid = ed.create_node("off", None, [0.3, -0.13, 1.374], 1.0);
    let untouched = ed.create_node("other", None, [0.3, 0.3, 0.3], 1.0);
    let before = ed.save_scene_text();

    assert_eq!(ed.snap_to_grid(&[on_grid], cell).unwrap(), 0);
    assert_eq!(ed.nodes[&on_grid].pos, [0.75, -1.75, 10.0]);
    let moved = ed
        .snap_to_grid(&[on_grid, off_grid, off_grid], cell)
        .unwrap();
    assert_eq!(moved, 1);
    assert_eq!(ed.nodes[&off_grid].pos, [0.25, -0.25, 1.25]);
    assert_eq!(ed.nodes[&untouched].pos, [0.3, 0.3, 0.3]);

    // Multiples of a non-dyadic cell snap to themselves exactly.
    let tenth = 0.1;
    let k = ed.create_node(
        "tenth",
        None,
        [3.0 * tenth, 17.0 * tenth, -9.0 * tenth],
        1.0,
    );
    let exact = ed.nodes[&k].pos;
    assert_eq!(ed.snap_to_grid(&[k], tenth).unwrap(), 0);
    assert_eq!(ed.nodes[&k].pos, exact);
    assert!(ed.undo());

    assert!(ed.undo());
    assert_eq!(ed.save_scene_text(), before);

    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(ed.snap_to_grid(&[off_grid], bad).is_err(), "cell {bad}");
    }
    assert!(ed.snap_to_grid(&[off_grid, 999], cell).is_err());
    assert_eq!(ed.save_scene_text(), before);
}

#[test]
fn rejects_dangling_prefab_without_overrides() {
    let base = small_scene().save_scene_text();
    let line = base.lines().find(|l| l.starts_with("node 1 ")).unwrap();
    let dangling = line.strip_suffix(" -").unwrap().to_string() + " ghost";
    let doc = replace_line(&base, "node 1 ", &dangling);
    let err = assert_rejected(&doc, "dangling prefab without overrides");
    assert!(
        err.to_string().contains("unregistered prefab 'ghost'"),
        "{err}"
    );

    // Same reference resolves once the prefab is declared.
    let declared = doc.replacen("node 1 ", "prefab ghost 1.0\nnode 1 ", 1);
    SceneEditor::new().load_scene_text(&declared).unwrap();
}

#[test]
fn rejects_invalid_script_rules() {
    let base = small_scene().save_scene_text();
    let cases = [
        ("rule r 0 c:NaN", "constant"),
        ("rule r 0 c:inf", "constant"),
        ("rule r 0 c:-inf", "constant"),
        ("rule r 1 c:0.0 k:0:NaN:1.0", "clamp bounds"),
        ("rule r 1 c:0.0 k:0:0.0:inf", "clamp bounds"),
        ("rule r 1 c:0.0 k:0:5.0:1.0", "clamp bounds"),
        ("rule r 0 a:999:999", "out-of-range"),
        ("rule r 1 c:1.0 m:0:2", "out-of-range"),
        ("rule r 0 k:7:0.0:1.0", "out-of-range"),
        ("rule r 0 a:0:0", "cycle"),
        ("rule r 0 k:0:0.0:1.0", "cycle"),
        // Disconnected cycle (nodes 1 and 2) not reachable from output 0.
        ("rule r 0 c:1.0 a:2:0 m:1:0", "cycle"),
    ];
    for (rule, expect) in cases {
        let doc = base.replacen("end\n", &format!("{rule}\nend\n"), 1);
        let err = assert_rejected(&doc, rule);
        assert!(err.to_string().contains(expect), "{rule}: {err}");
    }

    // Exactly MAX_NODES ops are accepted; one more is rejected.
    let ops = |n: usize| vec!["c:1.0"; n].join(" ");
    let at_cap = base.replacen(
        "end\n",
        &format!("rule r 0 {}\nend\n", ops(ScriptGraph::MAX_NODES)),
        1,
    );
    SceneEditor::new().load_scene_text(&at_cap).unwrap();
    let over = base.replacen(
        "end\n",
        &format!("rule r 0 {}\nend\n", ops(ScriptGraph::MAX_NODES + 1)),
        1,
    );
    let err = assert_rejected(&over, "oversized script graph");
    assert!(err.to_string().contains("1024 nodes"), "{err}");

    // A valid diamond DAG (shared input) still loads and evaluates.
    let good = base.replacen("end\n", "rule r 3 c:2.0 a:0:0 m:1:0 k:2:0.0:5.0\nend\n", 1);
    let mut ed = SceneEditor::new();
    ed.load_scene_text(&good).unwrap();
    let rule = &ed.script_rules[0];
    assert_eq!(rule.graph.eval(rule.output, &BTreeMap::new()).unwrap(), 5.0);
}
