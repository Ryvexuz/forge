//! Host integration tests for linked numbered-slot groups (`material-XX.bsg`)
//! and `graph_group_unlink` ("make unique").

use crate::scratch;

use desktop_studio::DesktopStudioApp as App;
use nodegraph::graph::NodeId;
use std::{fs, path::PathBuf};

fn scratch_dir(label: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), label)
}

fn query_graph(app: &mut App) -> String {
    app.run_script_text("query graph")
        .unwrap()
        .queries
        .remove(0)
        .1
}

fn query_ports(app: &mut App, node: NodeId) -> (Vec<String>, Vec<String>) {
    let reply = app
        .run_script_text(&format!("graph_ports {}", node.0))
        .unwrap()
        .queries
        .remove(0)
        .1;
    let (in_part, out_part) = reply.split_once(';').expect("in=...;out=...");
    let parse = |s: &str, prefix: &str| -> Vec<String> {
        let body = s.strip_prefix(prefix).unwrap();
        if body.is_empty() {
            Vec::new()
        } else {
            body.split(',').map(str::to_owned).collect()
        }
    };
    (parse(in_part, "in="), parse(out_part, "out="))
}

#[test]
fn linked_slot_insert_persists_asset_ref_across_save_and_reopen_and_propagates_edits() {
    let dir = scratch_dir("iw4h-linked-slot");
    let scene = dir.join("scene.bssession");

    // Author a reusable numbered slot 03 group: solid(0.25) -> invert -> out.
    let mut author = App::new_cpu_preview();
    author.set_material_library_dir(&dir);
    author
        .run_script_text(
            "graph_new
             graph_add image.solid 0 0 0.25
             graph_add image.invert 200 0
             graph_connect 0 1 a",
        )
        .unwrap();
    let slot_name = author
        .save_linked_material_slot(3, &[NodeId(0), NodeId(1)])
        .unwrap();
    assert_eq!(slot_name, "material-03");
    let slot_file = dir.join("material-03.bsg");
    assert!(slot_file.is_file());

    // Build a graph referencing linked slot 03 via `asset/material-03.bsg`.
    // Use `factor=1.0` so the blend outputs 100% of input `b` (the linked slot).
    let mut host = App::new_cpu_preview();
    host.set_material_library_dir(&dir);
    host.run_script_text(
        "graph_new
         graph_add image.solid 0 0 0.1
         graph_add image.blend 400 0 1.0
         graph_connect 0 1 a",
    )
    .unwrap();
    let slot_node = host.insert_linked_material_slot(3, None).unwrap();
    let (inputs, outputs) = query_ports(&mut host, slot_node);
    assert!(inputs.is_empty(), "unexpected inputs: {inputs:?}");
    assert_eq!(outputs.len(), 1, "expected 1 output: {outputs:?}");
    host.run_script_text(&format!(
        "graph_connect {} {} 1 b
         graph_assign 1 0",
        slot_node.0, outputs[0]
    ))
    .unwrap();

    let live_graph = query_graph(&mut host);
    assert!(
        live_graph.contains("asset/material-03.bsg"),
        "expected linked slot ref in graph: {live_graph}"
    );
    let pixels_v1 = host.workspace.interactive.paint.pixels.clone();

    // Save and cold-reopen: the `asset/material-03.bsg` reference must survive.
    host.save_session_to_path(&scene).unwrap();
    drop(host);

    let mut reopened = App::new_cpu_preview();
    reopened.load_session_from_path(&scene).unwrap();
    let reopened_graph = query_graph(&mut reopened);
    assert!(
        reopened_graph.contains("asset/material-03.bsg"),
        "linked slot ref lost on reopen: {reopened_graph}"
    );
    assert_eq!(reopened.workspace.interactive.paint.pixels, pixels_v1);

    // Edit slot 03 on disk (change solid 0.25 -> 0.85) and reload: edit propagates.
    let original_bsg = fs::read_to_string(&slot_file).unwrap();
    let updated_bsg = original_bsg.replace("value=0.25", "value=0.85");
    assert_ne!(original_bsg, updated_bsg);
    fs::write(&slot_file, &updated_bsg).unwrap();

    reopened.reload_linked_material_groups().unwrap();
    assert_ne!(
        reopened.workspace.interactive.paint.pixels, pixels_v1,
        "editing slot 03 must propagate on reload"
    );

    // Stale pre-edit session fails closed after slot asset edit (pinned payload_sha256 mismatch).
    let mut stale = App::new_cpu_preview();
    assert!(
        stale.load_session_from_path(&scene).is_err(),
        "stale pre-edit session must fail closed after linked slot edit"
    );

    // Saving the reloaded session and reopening cold keeps the updated pixels and asset ref.
    let scene_after = dir.join("scene_after.bssession");
    reopened.save_session_to_path(&scene_after).unwrap();
    let mut fresh = App::new_cpu_preview();
    fresh.load_session_from_path(&scene_after).unwrap();
    assert!(query_graph(&mut fresh).contains("asset/material-03.bsg"));
    assert_eq!(
        fresh.workspace.interactive.paint.pixels,
        reopened.workspace.interactive.paint.pixels
    );
}

#[test]
fn unlink_produces_independent_copy_preserving_wires_and_params() {
    let dir = scratch_dir("iw4h-unlink");
    let slot_file = dir.join("material-07.bsg");

    // Slot 07: external input `a` -> blend(b=solid(0.2), factor=0.5) -> out.
    let mut author = App::new_cpu_preview();
    author.set_material_library_dir(&dir);
    author
        .run_script_text(
            "graph_new
             graph_add image.solid 0 100 0.2
             graph_add image.blend 200 0 0.5
             graph_connect 0 1 b",
        )
        .unwrap();
    author
        .save_linked_material_slot(7, &[NodeId(0), NodeId(1)])
        .unwrap();

    // Draft with TWO instances of slot 07: one will be unlinked, one stays linked.
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&dir);
    app.run_script_text(
        "graph_new
         graph_add image.gradient 0 0
         graph_add image.solid 0 200 0.1
         graph_add image.blend 600 0 0.0
         graph_add image.blend 600 200 0.0",
    )
    .unwrap();
    let inst_unlinked = app.insert_linked_material_slot(7, None).unwrap();
    let inst_linked = app.insert_linked_material_slot(7, None).unwrap();
    let (in_u, out_u) = query_ports(&mut app, inst_unlinked);
    let (in_l, out_l) = query_ports(&mut app, inst_linked);
    assert_eq!(in_u.len(), 1);
    assert_eq!(out_u.len(), 1);
    assert_eq!(in_l.len(), 1);
    assert_eq!(out_l.len(), 1);

    app.run_script_text(&format!(
        "graph_connect 0 {} {}
         graph_connect {} {} 2 a
         graph_connect 1 2 b
         graph_connect 0 {} {}
         graph_connect {} {} 3 a
         graph_connect 1 3 b",
        inst_unlinked.0, in_u[0], inst_unlinked.0, out_u[0], inst_linked.0, in_l[0], inst_linked.0, out_l[0],
    ))
    .unwrap();

    let before_unlink = query_graph(&mut app);
    assert_eq!(
        before_unlink.matches("asset/material-07.bsg").count(),
        2,
        "{before_unlink}"
    );

    // Unlink first instance: replaces 1 instance with 2 inline nodes (solid + blend).
    let created = app.graph_group_unlink(inst_unlinked).unwrap();
    assert_eq!(created.len(), 2, "expected 2 inline nodes: {created:?}");

    let after_unlink = query_graph(&mut app);
    assert_eq!(
        after_unlink.matches("asset/material-07.bsg").count(),
        1,
        "only second instance should remain linked: {after_unlink}"
    );
    assert!(
        after_unlink.contains("value=0.2") && after_unlink.contains("factor=0.5"),
        "params must be preserved after unlink: {after_unlink}"
    );

    // External upstream wire from node 0 and downstream wire into node 2 must remain connected.
    let mut saw_from_0_to_inline = false;
    let mut saw_from_inline_to_2 = false;
    for line in after_unlink.lines() {
        if let Some((src, dst)) = line.split_once(',')
            && let (Some((sn, _)), Some((dn, _))) = (src.split_once('.'), dst.split_once('.'))
            && let (Ok(sn_id), Ok(dn_id)) = (sn.parse::<u64>(), dn.parse::<u64>())
        {
            if sn_id == 0 && created.contains(&NodeId(dn_id)) {
                saw_from_0_to_inline = true;
            }
            if created.contains(&NodeId(sn_id)) && dn_id == 2 {
                saw_from_inline_to_2 = true;
            }
        }
    }
    assert!(saw_from_0_to_inline, "upstream wire lost: {after_unlink}");
    assert!(saw_from_inline_to_2, "downstream wire lost: {after_unlink}");

    // Undo restores both linked instances atomically; redo restores unlink cleanly.
    app.run_script_text("graph_undo").unwrap();
    assert_eq!(query_graph(&mut app), before_unlink);
    app.run_script_text("graph_redo").unwrap();
    assert_eq!(query_graph(&mut app), after_unlink);

    // Edit slot 07 on disk (0.2 -> 0.9) and reload.
    let bsg = fs::read_to_string(&slot_file).unwrap();
    fs::write(&slot_file, bsg.replace("value=0.2", "value=0.9")).unwrap();
    app.reload_linked_material_groups().unwrap();

    // Assign a copy of the graph to inspect evaluated pixels for unlinked vs linked branches.
    // The unlinked branch keeps solid=0.2 while the linked branch reflects solid=0.9.
    let reloaded = query_graph(&mut app);
    assert!(
        reloaded.contains("value=0.2"),
        "unlinked inline copy must keep value=0.2: {reloaded}"
    );
    assert_eq!(reloaded.matches("asset/material-07.bsg").count(), 1);

    // Evaluate both branches directly through open_graph_in_dir.
    let mut doc = desktop_studio::ProceduralTextureGraph::open_graph_in_dir(&reloaded, &dir).unwrap();
    let nodegraph::value::Value::Image(img_unlinked) = doc.evaluate(NodeId(2), "out").unwrap()
    else {
        panic!("expected image from unlinked branch");
    };
    let nodegraph::value::Value::Image(img_linked) = doc.evaluate(NodeId(3), "out").unwrap() else {
        panic!("expected image from linked branch");
    };
    assert_ne!(
        img_unlinked.pixels, img_linked.pixels,
        "editing slot 07 must affect only the still-linked instance, not the unlinked copy"
    );
}

#[test]
fn linked_slot_and_unlink_fail_closed_on_invalid_inputs() {
    let dir = scratch_dir("iw4h-fail-closed");
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&dir);

    // Invalid slot numbers rejected.
    assert!(app.save_linked_material_slot(0, &[]).is_err());
    assert!(app.save_linked_material_slot(100, &[]).is_err());

    // Legacy-only `.bsgraph` slot gives an explicit error instead of silently expanding.
    fs::write(
        dir.join("material-02.bsgraph"),
        "schema=1\nkind=subgraph\nnodes\n0,image.solid,0,0,width=64;height=64;value=0.5\nedges\nexports\nout_0_out,0.out,out\n",
    )
    .unwrap();
    app.run_script_text("graph_new\ngraph_add image.solid 0 0 0.5")
        .unwrap();
    let err = app.insert_linked_material_slot(2, None).unwrap_err();
    assert!(err.contains("material-02.bsgraph"), "unexpected error: {err}");

    // Unlinking a plain node or unknown node fails closed without changing the draft.
    let before = query_graph(&mut app);
    assert!(app.graph_group_unlink(NodeId(0)).is_err());
    assert!(app.graph_group_unlink(NodeId(99)).is_err());
    assert_eq!(query_graph(&mut app), before);
}
