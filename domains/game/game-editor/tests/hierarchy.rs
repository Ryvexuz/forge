use std::collections::BTreeSet;
use std::f64::consts::FRAC_PI_2;

use game_editor::SceneEditor;

fn assert_vec3_approx(actual: [f64; 3], expected: [f64; 3], eps: f64) {
    for axis in 0..3 {
        assert!(
            (actual[axis] - expected[axis]).abs() <= eps,
            "axis {axis} mismatch: actual={actual:?}, expected={expected:?} (eps={eps})"
        );
    }
}

/// Apply extrinsic XYZ Euler rotation (Rz * Ry * Rx, radians) to a scaled vector,
/// matching `core/foundation/src/quat.rs` (`from_euler_xyz`) and
/// `platform/editor-shell/src/viewport_state.rs` (`to_row_major_3x4`).
fn rotate_xyz_scaled(pos: [f64; 3], rot_euler: [f64; 3], scale: [f64; 3]) -> [f64; 3] {
    let [sx_v, sy_v, sz_v] = [pos[0] * scale[0], pos[1] * scale[1], pos[2] * scale[2]];
    let (sx, cx) = rot_euler[0].sin_cos();
    let (sy, cy) = rot_euler[1].sin_cos();
    let (sz, cz) = rot_euler[2].sin_cos();

    let r00 = cy * cz;
    let r01 = cz * sx * sy - cx * sz;
    let r02 = cx * cz * sy + sx * sz;
    let r10 = cy * sz;
    let r11 = cx * cz + sx * sy * sz;
    let r12 = -cz * sx + cx * sy * sz;
    let r20 = -sy;
    let r21 = cy * sx;
    let r22 = cx * cy;

    [
        r00 * sx_v + r01 * sy_v + r02 * sz_v,
        r10 * sx_v + r11 * sy_v + r12 * sz_v,
        r20 * sx_v + r21 * sy_v + r22 * sz_v,
    ]
}

#[test]
fn reparent_node_rejects_invalid_targets_without_mutating_state_or_undo() {
    let mut ed = SceneEditor::new();
    let a = ed.create_node("a", None, [0.0, 0.0, 0.0], 1.0);
    let b = ed.create_node("b", Some(a), [1.0, 0.0, 0.0], 1.0);
    let c = ed.create_node("c", Some(b), [2.0, 0.0, 0.0], 1.0);
    let x = ed.create_node("x", None, [0.0, 0.0, 0.0], 1.0);

    // Prepare known undo AND redo states so any stray push_undo() is caught:
    // undo stack top -> x at [1.0, 0.0, 0.0]
    // current state  -> x at [2.0, 0.0, 0.0]
    // redo stack top -> x at [3.0, 0.0, 0.0]
    ed.move_node(x, [1.0, 0.0, 0.0]).unwrap();
    ed.move_node(x, [2.0, 0.0, 0.0]).unwrap();
    ed.move_node(x, [3.0, 0.0, 0.0]).unwrap();
    assert!(ed.undo());
    assert_vec3_approx(ed.nodes[&x].pos, [2.0, 0.0, 0.0], 1e-12);

    let snapshot = ed.nodes.clone();

    // Missing target node.
    assert!(ed.reparent_node(9999, None).is_err());
    assert_eq!(ed.nodes, snapshot);
    assert!(ed.reparent_node(9999, Some(a)).is_err());
    assert_eq!(ed.nodes, snapshot);

    // Self-parent.
    assert!(ed.reparent_node(a, Some(a)).is_err());
    assert_eq!(ed.nodes, snapshot);
    assert!(ed.reparent_node(c, Some(c)).is_err());
    assert_eq!(ed.nodes, snapshot);

    // 2-node cycle: a -> b, trying b -> a.
    assert!(ed.reparent_node(a, Some(b)).is_err());
    assert_eq!(ed.nodes, snapshot);

    // 3-node cycle: a -> b -> c, trying c -> a.
    assert!(ed.reparent_node(a, Some(c)).is_err());
    assert_eq!(ed.nodes, snapshot);

    // Dangling parent.
    assert!(ed.reparent_node(c, Some(9999)).is_err());
    assert_eq!(ed.nodes, snapshot);

    // Verify neither redo stack (would be cleared by push_undo) nor undo stack was altered.
    assert!(ed.redo());
    assert_vec3_approx(ed.nodes[&x].pos, [3.0, 0.0, 0.0], 1e-12);
    assert!(ed.undo());
    assert_vec3_approx(ed.nodes[&x].pos, [2.0, 0.0, 0.0], 1e-12);
    assert!(ed.undo());
    assert_vec3_approx(ed.nodes[&x].pos, [1.0, 0.0, 0.0], 1e-12);
    assert!(ed.undo());
    assert_vec3_approx(ed.nodes[&x].pos, [0.0, 0.0, 0.0], 1e-12);

    // Valid reparenting succeeds and participates in undo/redo.
    assert!(ed.reparent_node(c, Some(x)).is_ok());
    assert_eq!(ed.nodes[&c].parent, Some(x));
    assert!(ed.undo());
    assert_eq!(ed.nodes[&c].parent, Some(b));
    assert!(ed.redo());
    assert_eq!(ed.nodes[&c].parent, Some(x));
}

#[test]
fn reparent_node_rejects_parent_inside_preexisting_cycle() {
    let mut ed = SceneEditor::new();
    let p = ed.create_node("p", None, [0.0; 3], 1.0);
    let q = ed.create_node("q", Some(p), [0.0; 3], 1.0);
    let r = ed.create_node("r", None, [0.0; 3], 1.0);
    ed.move_node(r, [5.0, 0.0, 0.0]).unwrap();
    ed.move_node(r, [6.0, 0.0, 0.0]).unwrap();
    assert!(ed.undo());

    // Inject cycle p -> q -> p.
    ed.nodes.get_mut(&p).unwrap().parent = Some(q);
    let snapshot = ed.nodes.clone();

    assert!(ed.reparent_node(r, Some(p)).is_err());
    assert_eq!(ed.nodes, snapshot);

    // Redo stack remained intact.
    assert!(ed.redo());
    assert_vec3_approx(ed.nodes[&r].pos, [6.0, 0.0, 0.0], 1e-12);
}

#[test]
fn children_of_returns_sorted_direct_children() {
    let mut ed = SceneEditor::new();
    let c_early = ed.create_node("early", None, [0.0; 3], 1.0);
    let root = ed.create_node("root", None, [0.0; 3], 1.0);
    let child_mid = ed.create_node("mid", Some(root), [0.0; 3], 1.0);
    let grandchild = ed.create_node("grand", Some(child_mid), [0.0; 3], 1.0);
    let child_late = ed.create_node("late", Some(root), [0.0; 3], 1.0);
    let _unrelated = ed.create_node("other", None, [0.0; 3], 1.0);

    // Attach earlier ID last to verify sorting is by ID, not attachment order.
    ed.reparent_node(c_early, Some(root)).unwrap();

    assert_eq!(ed.children_of(root), vec![c_early, child_mid, child_late]);
    assert_eq!(ed.children_of(child_mid), vec![grandchild]);
    assert!(ed.children_of(grandchild).is_empty());
    assert!(ed.children_of(9999).is_empty());
}

#[test]
fn ancestors_of_returns_nearest_first_and_errors_on_invalid_chains() {
    let mut ed = SceneEditor::new();
    let root = ed.create_node("root", None, [0.0; 3], 1.0);
    let mid = ed.create_node("mid", Some(root), [0.0; 3], 1.0);
    let leaf = ed.create_node("leaf", Some(mid), [0.0; 3], 1.0);

    assert_eq!(ed.ancestors_of(root), Ok(vec![]));
    assert_eq!(ed.ancestors_of(mid), Ok(vec![root]));
    assert_eq!(ed.ancestors_of(leaf), Ok(vec![mid, root]));
    assert!(ed.ancestors_of(9999).is_err());

    // Dangling parent.
    let orphan = ed.create_node("orphan", None, [0.0; 3], 1.0);
    ed.nodes.get_mut(&orphan).unwrap().parent = Some(8888);
    assert!(ed.ancestors_of(orphan).is_err());

    // Self-cycle.
    let self_loop = ed.create_node("self", None, [0.0; 3], 1.0);
    ed.nodes.get_mut(&self_loop).unwrap().parent = Some(self_loop);
    assert!(ed.ancestors_of(self_loop).is_err());

    // 2-node cycle.
    let p = ed.create_node("p", None, [0.0; 3], 1.0);
    let q = ed.create_node("q", Some(p), [0.0; 3], 1.0);
    ed.nodes.get_mut(&p).unwrap().parent = Some(q);
    assert!(ed.ancestors_of(p).is_err());
    assert!(ed.ancestors_of(q).is_err());

    // 3-node cycle.
    let x = ed.create_node("x", None, [0.0; 3], 1.0);
    let y = ed.create_node("y", Some(x), [0.0; 3], 1.0);
    let z = ed.create_node("z", Some(y), [0.0; 3], 1.0);
    ed.nodes.get_mut(&x).unwrap().parent = Some(z);
    assert!(ed.ancestors_of(x).is_err());
    assert!(ed.ancestors_of(y).is_err());
    assert!(ed.ancestors_of(z).is_err());
}

#[test]
fn subtree_of_is_preorder_sorted_and_cycle_safe() {
    let mut ed = SceneEditor::new();
    let root = ed.create_node("root", None, [0.0; 3], 1.0);
    let b = ed.create_node("b", Some(root), [0.0; 3], 1.0);
    let a = ed.create_node("a", None, [0.0; 3], 1.0);
    let c = ed.create_node("c", Some(root), [0.0; 3], 1.0);
    let b1 = ed.create_node("b1", Some(b), [0.0; 3], 1.0);
    let b2 = ed.create_node("b2", Some(b), [0.0; 3], 1.0);
    let c1 = ed.create_node("c1", Some(c), [0.0; 3], 1.0);
    ed.reparent_node(a, Some(root)).unwrap();

    // IDs are root=1, b=2, a=3, c=4, b1=5, b2=6, c1=7.
    // Pre-order with sorted children at each node:
    assert_eq!(ed.subtree_of(root), Ok(vec![root, b, b1, b2, a, c, c1]));
    assert_eq!(ed.subtree_of(b), Ok(vec![b, b1, b2]));
    assert_eq!(ed.subtree_of(c1), Ok(vec![c1]));
    assert!(ed.subtree_of(9999).is_err());

    // Self-cycle terminates without duplicates.
    let s = ed.create_node("self", None, [0.0; 3], 1.0);
    let s_child = ed.create_node("self_child", Some(s), [0.0; 3], 1.0);
    ed.nodes.get_mut(&s).unwrap().parent = Some(s);
    assert_eq!(ed.subtree_of(s), Ok(vec![s, s_child]));

    // 2-node cycle with attached descendant terminates cleanly with unique IDs.
    let p = ed.create_node("p", None, [0.0; 3], 1.0);
    let q = ed.create_node("q", Some(p), [0.0; 3], 1.0);
    let r = ed.create_node("r", Some(q), [0.0; 3], 1.0);
    ed.nodes.get_mut(&p).unwrap().parent = Some(q);
    let sub = ed.subtree_of(p).unwrap();
    assert_eq!(sub, vec![p, q, r]);
}

#[test]
fn validate_hierarchy_checks_dangling_parents_and_cycles() {
    let mut ed = SceneEditor::new();
    assert!(ed.validate_hierarchy().is_ok());

    let r1 = ed.create_node("r1", None, [0.0; 3], 1.0);
    let c1 = ed.create_node("c1", Some(r1), [0.0; 3], 1.0);
    let g1 = ed.create_node("g1", Some(c1), [0.0; 3], 1.0);
    let r2 = ed.create_node("r2", None, [0.0; 3], 1.0);
    assert!(ed.validate_hierarchy().is_ok());

    // Dangling parent.
    ed.nodes.get_mut(&r2).unwrap().parent = Some(4242);
    assert!(ed.validate_hierarchy().is_err());
    ed.nodes.get_mut(&r2).unwrap().parent = None;
    assert!(ed.validate_hierarchy().is_ok());

    // Self-cycle.
    ed.nodes.get_mut(&r2).unwrap().parent = Some(r2);
    assert!(ed.validate_hierarchy().is_err());
    ed.nodes.get_mut(&r2).unwrap().parent = None;
    assert!(ed.validate_hierarchy().is_ok());

    // 2-node cycle.
    ed.nodes.get_mut(&r1).unwrap().parent = Some(c1);
    assert!(ed.validate_hierarchy().is_err());
    ed.nodes.get_mut(&r1).unwrap().parent = None;
    assert!(ed.validate_hierarchy().is_ok());

    // 3-node cycle.
    ed.nodes.get_mut(&r1).unwrap().parent = Some(g1);
    assert!(ed.validate_hierarchy().is_err());
}

#[test]
fn world_position_root_and_three_level_translation() {
    let mut ed = SceneEditor::new();
    let root = ed.create_node("root", None, [1.0, 2.0, 3.0], 1.0);
    let mid = ed.create_node("mid", Some(root), [-4.0, 5.0, 0.5], 1.0);
    let leaf = ed.create_node("leaf", Some(mid), [10.0, -1.0, 2.5], 1.0);

    assert_vec3_approx(ed.world_position(root).unwrap(), [1.0, 2.0, 3.0], 1e-12);
    assert_vec3_approx(ed.world_position(mid).unwrap(), [-3.0, 7.0, 3.5], 1e-12);
    assert_vec3_approx(ed.world_position(leaf).unwrap(), [7.0, 6.0, 6.0], 1e-12);
}

#[test]
fn world_position_applies_xyz_euler_rotation_and_scale() {
    let mut ed = SceneEditor::new();
    let parent = ed.create_node("parent", None, [10.0, 20.0, 30.0], 1.0);
    let child = ed.create_node("child", Some(parent), [1.0, 2.0, 3.0], 1.0);

    // 90-degree Y rotation (radians) + non-uniform scale:
    // scale * child.pos = [2, 6, 12]
    // Ry(+pi/2) * [2, 6, 12] = [12, 6, -2]
    // + parent.pos [10, 20, 30] = [22, 26, 28]
    let p_node = ed.nodes.get_mut(&parent).unwrap();
    p_node.rot_euler = [0.0, FRAC_PI_2, 0.0];
    p_node.scale = [2.0, 3.0, 4.0];

    assert_vec3_approx(ed.world_position(parent).unwrap(), [10.0, 20.0, 30.0], 1e-12);
    assert_vec3_approx(ed.world_position(child).unwrap(), [22.0, 26.0, 28.0], 1e-12);

    // Third level composes parent->child->grandchild transforms in order.
    let grandchild = ed.create_node("grandchild", Some(child), [1.0, 0.0, 0.0], 1.0);
    let c_node = ed.nodes.get_mut(&child).unwrap();
    c_node.rot_euler = [0.0, 0.0, FRAC_PI_2];
    c_node.scale = [1.0, 3.0, 1.0];

    let in_parent = rotate_xyz_scaled([1.0, 0.0, 0.0], [0.0, 0.0, FRAC_PI_2], [1.0, 3.0, 1.0]);
    let child_local_grand = [
        in_parent[0] + 1.0,
        in_parent[1] + 2.0,
        in_parent[2] + 3.0,
    ];
    let in_world = rotate_xyz_scaled(child_local_grand, [0.0, FRAC_PI_2, 0.0], [2.0, 3.0, 4.0]);
    let expected_grand = [
        in_world[0] + 10.0,
        in_world[1] + 20.0,
        in_world[2] + 30.0,
    ];
    assert_vec3_approx(ed.world_position(grandchild).unwrap(), expected_grand, 1e-12);

    // Arbitrary combined XYZ Euler angles verify exact Rz * Ry * Rx order.
    let euler = [0.3, -0.5, 0.7];
    let scale = [1.5, 0.5, 2.0];
    let offset = [2.0, -3.0, 4.0];
    let parent_pos = [-1.0, 5.0, -2.0];
    let r = ed.create_node("r", None, parent_pos, 1.0);
    let rc = ed.create_node("rc", Some(r), offset, 1.0);
    {
        let rn = ed.nodes.get_mut(&r).unwrap();
        rn.rot_euler = euler;
        rn.scale = scale;
    }
    let rotated = rotate_xyz_scaled(offset, euler, scale);
    let expected = [
        parent_pos[0] + rotated[0],
        parent_pos[1] + rotated[1],
        parent_pos[2] + rotated[2],
    ];
    assert_vec3_approx(ed.world_position(rc).unwrap(), expected, 1e-12);
}

#[test]
fn world_position_rejects_missing_dangling_cycles_and_non_finite() {
    let mut ed = SceneEditor::new();
    assert!(ed.world_position(9999).is_err());

    // Dangling parent.
    let d = ed.create_node("d", None, [1.0, 2.0, 3.0], 1.0);
    ed.nodes.get_mut(&d).unwrap().parent = Some(7777);
    assert!(ed.world_position(d).is_err());

    // 2-node cycle.
    let p = ed.create_node("p", None, [0.0; 3], 1.0);
    let q = ed.create_node("q", Some(p), [1.0, 0.0, 0.0], 1.0);
    ed.nodes.get_mut(&p).unwrap().parent = Some(q);
    assert!(ed.world_position(p).is_err());
    assert!(ed.world_position(q).is_err());

    // Self-cycle.
    let s = ed.create_node("s", None, [0.0; 3], 1.0);
    ed.nodes.get_mut(&s).unwrap().parent = Some(s);
    assert!(ed.world_position(s).is_err());

    // Non-finite pos, rot_euler, and scale on self and on ancestor.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut e = SceneEditor::new();
        let parent = e.create_node("parent", None, [0.0; 3], 1.0);
        let child = e.create_node("child", Some(parent), [1.0, 0.0, 0.0], 1.0);

        e.nodes.get_mut(&child).unwrap().pos = [bad, 0.0, 0.0];
        assert!(e.world_position(child).is_err(), "child pos={bad}");
        e.nodes.get_mut(&child).unwrap().pos = [1.0, 0.0, 0.0];

        e.nodes.get_mut(&child).unwrap().rot_euler = [0.0, bad, 0.0];
        assert!(e.world_position(child).is_err(), "child rot={bad}");
        e.nodes.get_mut(&child).unwrap().rot_euler = [0.0; 3];

        e.nodes.get_mut(&child).unwrap().scale = [1.0, 1.0, bad];
        assert!(e.world_position(child).is_err(), "child scale={bad}");
        e.nodes.get_mut(&child).unwrap().scale = [1.0; 3];

        e.nodes.get_mut(&parent).unwrap().pos = [0.0, bad, 0.0];
        assert!(e.world_position(child).is_err(), "parent pos={bad}");
        e.nodes.get_mut(&parent).unwrap().pos = [0.0; 3];

        e.nodes.get_mut(&parent).unwrap().rot_euler = [bad, 0.0, 0.0];
        assert!(e.world_position(child).is_err(), "parent rot={bad}");
        e.nodes.get_mut(&parent).unwrap().rot_euler = [0.0; 3];

        e.nodes.get_mut(&parent).unwrap().scale = [bad, 1.0, 1.0];
        assert!(e.world_position(child).is_err(), "parent scale={bad}");
    }

    // Finite inputs that overflow during transform composition.
    let mut ov = SceneEditor::new();
    let ov_parent = ov.create_node("ov_parent", None, [0.0; 3], 1.0);
    ov.nodes.get_mut(&ov_parent).unwrap().scale = [10.0, 1.0, 1.0];
    let ov_child = ov.create_node("ov_child", Some(ov_parent), [1e308, 0.0, 0.0], 1.0);
    assert!(ov.world_position(ov_child).is_err());
}

#[test]
fn delete_subtree_is_atomic_for_undo_and_redo() {
    let mut ed = SceneEditor::new();
    let keep = ed.create_node("keep", None, [0.0; 3], 1.0);
    let root = ed.create_node("root", None, [1.0, 0.0, 0.0], 1.0);
    let child_a = ed.create_node("child_a", Some(root), [2.0, 0.0, 0.0], 1.0);
    let child_b = ed.create_node("child_b", Some(root), [3.0, 0.0, 0.0], 1.0);
    let grand_a1 = ed.create_node("grand_a1", Some(child_a), [4.0, 0.0, 0.0], 1.0);
    let grand_a2 = ed.create_node("grand_a2", Some(child_a), [5.0, 0.0, 0.0], 1.0);

    // Distinct prior edit so we verify delete_subtree pushed exactly ONE undo frame.
    ed.move_node(keep, [9.0, 0.0, 0.0]).unwrap();
    let before_delete = ed.nodes.clone();

    let removed = ed.delete_subtree(root);
    let removed_set: BTreeSet<u64> = removed.iter().copied().collect();
    let expected_set: BTreeSet<u64> = [root, child_a, child_b, grand_a1, grand_a2]
        .into_iter()
        .collect();
    assert_eq!(removed.len(), 5);
    assert_eq!(removed_set, expected_set);
    assert_eq!(ed.nodes.len(), 1);
    assert!(ed.nodes.contains_key(&keep));

    // Single undo restores the entire subtree and all parent links.
    assert!(ed.undo());
    assert_eq!(ed.nodes, before_delete);
    assert_eq!(ed.nodes[&grand_a1].parent, Some(child_a));
    assert_eq!(ed.nodes[&grand_a2].parent, Some(child_a));
    assert_eq!(ed.nodes[&child_a].parent, Some(root));
    assert_eq!(ed.nodes[&child_b].parent, Some(root));

    // Single redo removes the entire subtree again.
    assert!(ed.redo());
    assert_eq!(ed.nodes.len(), 1);
    assert!(ed.nodes.contains_key(&keep));

    // Undo delete_subtree once, then the next undo reverts the earlier move_node.
    assert!(ed.undo());
    assert_eq!(ed.nodes, before_delete);
    assert!(ed.undo());
    assert_vec3_approx(ed.nodes[&keep].pos, [0.0; 3], 1e-12);
    assert_eq!(ed.nodes.len(), 6);
}

#[test]
fn delete_subtree_missing_id_returns_empty_without_dirtying_undo() {
    let mut ed = SceneEditor::new();
    let a = ed.create_node("a", None, [0.0; 3], 1.0);
    ed.move_node(a, [1.0, 0.0, 0.0]).unwrap();
    ed.move_node(a, [2.0, 0.0, 0.0]).unwrap();
    ed.move_node(a, [3.0, 0.0, 0.0]).unwrap();
    assert!(ed.undo());

    let snapshot = ed.nodes.clone();
    assert!(ed.delete_subtree(9999).is_empty());
    assert_eq!(ed.nodes, snapshot);

    // Redo and undo stacks were untouched.
    assert!(ed.redo());
    assert_vec3_approx(ed.nodes[&a].pos, [3.0, 0.0, 0.0], 1e-12);
    assert!(ed.undo());
    assert_vec3_approx(ed.nodes[&a].pos, [2.0, 0.0, 0.0], 1e-12);
    assert!(ed.undo());
    assert_vec3_approx(ed.nodes[&a].pos, [1.0, 0.0, 0.0], 1e-12);
}

#[test]
fn delete_subtree_handles_injected_cycles_cleanly() {
    // 2-node cycle with a child attached to the cycle.
    let mut ed = SceneEditor::new();
    let keep = ed.create_node("keep", None, [0.0; 3], 1.0);
    let p = ed.create_node("p", None, [1.0, 0.0, 0.0], 1.0);
    let q = ed.create_node("q", Some(p), [2.0, 0.0, 0.0], 1.0);
    let r = ed.create_node("r", Some(q), [3.0, 0.0, 0.0], 1.0);
    ed.nodes.get_mut(&p).unwrap().parent = Some(q);
    let before = ed.nodes.clone();

    let removed = ed.delete_subtree(p);
    let removed_set: BTreeSet<u64> = removed.iter().copied().collect();
    assert_eq!(removed.len(), 3);
    assert_eq!(removed_set, [p, q, r].into_iter().collect());
    assert_eq!(ed.nodes.len(), 1);
    assert!(ed.nodes.contains_key(&keep));

    assert!(ed.undo());
    assert_eq!(ed.nodes, before);

    // Self-cycle with a child.
    let mut ed2 = SceneEditor::new();
    let s = ed2.create_node("s", None, [0.0; 3], 1.0);
    let sc = ed2.create_node("sc", Some(s), [0.0; 3], 1.0);
    let other = ed2.create_node("other", None, [0.0; 3], 1.0);
    ed2.nodes.get_mut(&s).unwrap().parent = Some(s);

    let removed2 = ed2.delete_subtree(s);
    let removed2_set: BTreeSet<u64> = removed2.iter().copied().collect();
    assert_eq!(removed2.len(), 2);
    assert_eq!(removed2_set, [s, sc].into_iter().collect());
    assert_eq!(ed2.nodes.len(), 1);
    assert!(ed2.nodes.contains_key(&other));
}
