//! Acceptance tests for Forge Integration Wave 1 Track IW1-C:
//! - `image.add`, `image.multiply`, `image.threshold` script/API/UI support and exact pixel math
//! - Named group & graph library persistence, listing, loading, and numbered-slot compatibility
//! - Linked reusable group propagation on library edit + reload/re-eval
//! - Fail-closed invariants: 64-node cap (direct + expanded), 16 KiB cap, invalid/unknown node
//!   kinds, cycle rejection (wire + self/mutual linked groups), invalid names, and symlinks

use crate::scratch;
use foundation::path::Canonical as _;

use desktop_studio::{
    DesktopStudioApp as App, ProceduralTextureGraph, modes_ui::ModeUiAction,
    studio_shell::StudioId, win32_host::HostEvent as E,
};
use nodegraph::graph::NodeId;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn scratch_dir(label: &str) -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), label)
}

fn gradient_luma(x: usize) -> f32 {
    (2 * x + 1) as f32 / 128.0
}

fn expected_rgba(luma: f32, tint: [u8; 4]) -> [u8; 4] {
    let s = luma.clamp(0.0, 1.0);
    let r = (24.0 + s * f32::from(tint[0]) * 0.92)
        .round()
        .clamp(0.0, 255.0) as u8;
    let g = (28.0 + s * f32::from(tint[1]) * 0.92)
        .round()
        .clamp(0.0, 255.0) as u8;
    let b = (36.0 + s * f32::from(tint[2]) * 0.92)
        .round()
        .clamp(0.0, 255.0) as u8;
    [r, g, b, 255]
}

fn assert_canvas_matches_luma(app: &App, luma_at: impl Fn(usize, usize) -> f32) {
    let tint = app.workspace.interactive.paint.brush_color;
    assert_eq!(app.workspace.interactive.paint.pixels.len(), 64 * 64);
    for y in 0..64 {
        for x in 0..64 {
            let idx = y * 64 + x;
            let expected = expected_rgba(luma_at(x, y), tint);
            let actual = app.workspace.interactive.paint.pixels[idx];
            assert_eq!(
                actual, expected,
                "pixel mismatch at ({x}, {y}) [idx {idx}]: expected {expected:?}, got {actual:?}"
            );
        }
    }
}

fn query_graph(app: &mut App) -> String {
    app.run_script_text("query graph")
        .unwrap()
        .queries
        .remove(0)
        .1
}

fn query_ports(app: &mut App, node: &str) -> (Vec<String>, Vec<String>) {
    let reply = app
        .run_script_text(&format!("graph_ports {node}"))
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

fn click(app: &mut App, x: i32, y: i32) {
    for event in [
        E::Click { x, y },
        E::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        E::ViewportPointerUp,
    ] {
        assert!(app.handle_event(event).unwrap());
    }
}

fn open_panel_new_draft(app: &mut App) {
    app.select_studio(StudioId::ImageTexture);
    click(app, 80, 283); // Material Graph
    click(app, 302, 90); // New
    assert_eq!(query_graph(app), "schema=1\nkind=graph\nnodes\nedges\n");
}

#[test]
fn image_add_multiply_and_threshold_match_exact_pixel_math_and_param_edits() {
    let mut app = App::new_cpu_preview();

    // 1) image.add: grad(x) + 0.25 (including clamping above 1.0 for x >= 48)
    let out = app
        .run_script_text(
            "graph_new
             graph_add image.gradient 0 0
             graph_add image.solid 0 100 0.25
             graph_add image.add 200 0
             graph_add image.blend 400 0 0.0
             graph_connect 0 2 a
             graph_connect 1 2 b
             graph_connect 2 3 a
             graph_connect 1 3 b
             graph_assign 3 1",
        )
        .unwrap();
    assert_eq!(out.queries.len(), 4);
    assert_canvas_matches_luma(&app, |x, _| gradient_luma(x) + 0.25);

    // Live parameter edit on solid shifts image.add output deterministically.
    app.run_script_text("graph_set 1 value 0.4").unwrap();
    assert_canvas_matches_luma(&app, |x, _| gradient_luma(x) + 0.4_f32);

    // 2) image.multiply: (grad(x) * 0.5) blended with solid(0.5) at factor=0.2
    app.run_script_text(
        "graph_new
         graph_add image.gradient 0 0
         graph_add image.solid 0 100 0.5
         graph_add image.multiply 200 0
         graph_add image.blend 400 0 0.2
         graph_connect 0 2 a
         graph_connect 1 2 b
         graph_connect 2 3 a
         graph_connect 1 3 b
         graph_assign 3 1",
    )
    .unwrap();
    assert_canvas_matches_luma(&app, |x, _| {
        let mul = gradient_luma(x) * 0.5_f32;
        mul * (1.0_f32 - 0.2_f32) + 0.5_f32 * 0.2_f32
    });

    app.run_script_text("graph_set 3 factor 0.0").unwrap();
    assert_canvas_matches_luma(&app, |x, _| gradient_luma(x) * 0.5_f32);

    // 3) image.threshold: draft edit level=0.25 -> live edit level=0.75 -> undo/redo
    app.run_script_text(
        "graph_new
         graph_add image.gradient 0 0
         graph_add image.threshold 200 0 0.5
         graph_add image.solid 0 100 0.25
         graph_add image.blend 400 0 0.0
         graph_set 1 level 0.25
         graph_connect 0 1 a
         graph_connect 1 3 a
         graph_connect 2 3 b",
    )
    .unwrap();
    assert!(query_graph(&mut app).contains("level=0.25"));
    app.run_script_text("graph_assign 3 2").unwrap();
    assert_canvas_matches_luma(
        &app,
        |x, _| if gradient_luma(x) >= 0.25 { 1.0 } else { 0.0 },
    );
    // Verify boundary texels explicitly: x=15 -> 31/128 < 0.25; x=16 -> 33/128 >= 0.25.
    let tint = app.workspace.interactive.paint.brush_color;
    assert_eq!(
        app.workspace.interactive.paint.pixels[15],
        expected_rgba(0.0, tint)
    );
    assert_eq!(
        app.workspace.interactive.paint.pixels[16],
        expected_rgba(1.0, tint)
    );

    // Live threshold level edit changes boundary from x=16 to x=48.
    app.run_script_text("graph_set 1 level 0.75").unwrap();
    assert_canvas_matches_luma(
        &app,
        |x, _| if gradient_luma(x) >= 0.75 { 1.0 } else { 0.0 },
    );
    assert_eq!(
        app.workspace.interactive.paint.pixels[47],
        expected_rgba(0.0, tint)
    );
    assert_eq!(
        app.workspace.interactive.paint.pixels[48],
        expected_rgba(1.0, tint)
    );

    // Invalid live parameter edits fail closed and preserve pixels.
    let at_75 = app.workspace.interactive.paint.pixels.clone();
    for bad in [
        "graph_set 1 level -0.01",
        "graph_set 1 level 1.01",
        "graph_set 1 level NaN",
        "graph_set 1 level inf",
    ] {
        assert!(app.run_script_text(bad).is_err(), "accepted {bad}");
        assert_eq!(app.workspace.interactive.paint.pixels, at_75);
    }

    // Undo/redo on live threshold level edit.
    app.run_script_text("graph_undo").unwrap();
    assert_canvas_matches_luma(
        &app,
        |x, _| if gradient_luma(x) >= 0.25 { 1.0 } else { 0.0 },
    );
    app.run_script_text("graph_redo").unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels, at_75);

    // Wrong param counts / ranges on graph_add fail closed.
    app.run_script_text("graph_new").unwrap();
    for bad in [
        "graph_add image.add 0 0 0.5",
        "graph_add image.multiply 0 0 0.5",
        "graph_add image.threshold 0 0",
        "graph_add image.threshold 0 0 1.5",
        "graph_add image.threshold 0 0 -0.1",
        "graph_add image.threshold 0 0 NaN",
    ] {
        assert!(app.run_script_text(bad).is_err(), "accepted {bad}");
    }
    app.run_script_text("graph_abort").unwrap();

    // Panel UI controls for + ADD, + MULTIPLY, + THRESHOLD and +/- 0.05 level editing.
    let mut ui_app = App::new_cpu_preview();
    open_panel_new_draft(&mut ui_app);
    click(&mut ui_app, 90, 187); // + ADD (#0)
    click(&mut ui_app, 204, 187); // + MULTIPLY (#1)
    click(&mut ui_app, 322, 187); // + THRESHOLD (#2, selected, level=0.5)
    let draft_text = query_graph(&mut ui_app);
    assert!(draft_text.contains("0,image.add"), "{draft_text}");
    assert!(draft_text.contains("1,image.multiply"), "{draft_text}");
    assert!(
        draft_text.contains("2,image.threshold") && draft_text.contains("level=0.5"),
        "{draft_text}"
    );
    click(&mut ui_app, 1194, 371); // + 0.05 -> level=0.55
    assert!(query_graph(&mut ui_app).contains("level=0.55"));
    click(&mut ui_app, 962, 371); // - 0.05 -> level=0.5
    assert!(query_graph(&mut ui_app).contains("level=0.5"));
}

#[test]
fn named_group_library_persists_across_fresh_sessions_and_preserves_legacy_slots() {
    let dir = scratch_dir("matlib-persist");
    let scene = dir.join("project.bssession");

    // Session 1: build a multi-node reusable group `rust_metal` with one open input port:
    //   external gradient -> multiply(b = solid(0.5)) -> add(b = solid(0.1))
    // Save only nodes 1, 2, 3, 4 so gradient #0 stays external.
    let mut author = App::new_cpu_preview();
    author.set_material_library_dir(&dir);
    author
        .run_script_text(
            "graph_new
             graph_add image.gradient 0 0
             graph_add image.solid 0 100 0.5
             graph_add image.multiply 200 0
             graph_add image.solid 200 100 0.1
             graph_add image.add 400 0
             graph_connect 0 2 a
             graph_connect 1 2 b
             graph_connect 2 4 a
             graph_connect 3 4 b
             graph_group_save rust_metal 1 2 3 4",
        )
        .unwrap();
    let group_file = dir.join("rust_metal.bsg");
    assert!(group_file.is_file(), "rust_metal.bsg must be written");
    let group_text = fs::read_to_string(&group_file).unwrap();
    assert!(group_text.starts_with("schema=1\nkind=subgraph\n"));
    assert!(!group_text.contains("image.gradient"));
    assert_eq!(author.list_material_groups().unwrap(), vec!["rust_metal"]);
    let listed = author
        .run_script_text("graph_group_list")
        .unwrap()
        .queries
        .remove(0)
        .1;
    assert_eq!(listed, "rust_metal");
    drop(author);

    // Session 2 (fresh project/session): insert `rust_metal` by name, wire external gradient,
    // evaluate, save both `.bssession` and named graph `hero_rust`, and check legacy slot compat.
    let mut fresh = App::new_cpu_preview();
    fresh.set_material_library_dir(&dir);
    assert_eq!(fresh.list_material_groups().unwrap(), vec!["rust_metal"]);

    fresh.run_script_text("graph_new").unwrap();
    let grad = fresh
        .run_script_text("graph_add image.gradient 0 0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let grp = fresh
        .run_script_text("graph_group_insert rust_metal 200 0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let solid = fresh
        .run_script_text("graph_add image.solid 0 120 0.25")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let blend = fresh
        .run_script_text("graph_add image.blend 400 0 0.0")
        .unwrap()
        .queries
        .remove(0)
        .1;

    let (in_ports, out_ports) = query_ports(&mut fresh, &grp);
    assert_eq!(
        in_ports.len(),
        1,
        "expected 1 open input port: {in_ports:?}"
    );
    assert_eq!(out_ports.len(), 1, "expected 1 output port: {out_ports:?}");
    fresh
        .run_script_text(&format!(
            "graph_connect {grad} {grp} {}
             graph_connect {grp} {blend} a
             graph_connect {solid} {blend} b
             graph_save hero_rust
             graph_assign {blend} {solid}",
            in_ports[0]
        ))
        .unwrap();

    assert_canvas_matches_luma(&fresh, |x, _| gradient_luma(x) * 0.5_f32 + 0.1_f32);
    let expected_pixels = fresh.workspace.interactive.paint.pixels.clone();
    assert!(query_graph(&mut fresh).contains("asset/rust_metal.bsg"));
    assert_eq!(fresh.list_material_graphs().unwrap(), vec!["hero_rust"]);
    fresh.save_session_to_path(&scene).unwrap();
    drop(fresh);

    // Session 3: reopen saved `.bssession` -> output pixels are identical and link is preserved.
    let mut reopened = App::new_cpu_preview();
    reopened.set_material_library_dir(&dir);
    reopened.load_session_from_path(&scene).unwrap();
    assert_eq!(reopened.workspace.interactive.paint.pixels, expected_pixels);
    assert!(query_graph(&mut reopened).contains("asset/rust_metal.bsg"));
    drop(reopened);

    // Session 4: load named graph `hero_rust` in a fresh session -> identical pixels.
    let mut from_named = App::new_cpu_preview();
    from_named.set_material_library_dir(&dir);
    assert_eq!(
        from_named
            .run_script_text("graph_list")
            .unwrap()
            .queries
            .remove(0)
            .1,
        "hero_rust"
    );
    from_named
        .run_script_text(&format!(
            "graph_load hero_rust
             graph_assign {blend} {solid}"
        ))
        .unwrap();
    assert_eq!(
        from_named.workspace.interactive.paint.pixels,
        expected_pixels
    );

    // Backward compatibility: legacy `material-01.bsgraph` coexists in the same directory,
    // stays hidden from named graph/group listings, cannot be overwritten by `graph_save`,
    // and still works through the panel's legacy slot Save/Insert workflow.
    let legacy_file = dir.join("material-01.bsgraph");
    let mut legacy = App::new_cpu_preview();
    legacy.set_material_library_dir(&dir);
    open_panel_new_draft(&mut legacy);
    click(&mut legacy, 190, 150); // + SOLID (#0)
    click(&mut legacy, 198, 222); // mark #0
    click(&mut legacy, 990, 612); // SAVE GROUP -> material-01.bsgraph
    assert!(legacy_file.is_file());
    assert_eq!(legacy.list_material_graphs().unwrap(), vec!["hero_rust"]);
    assert_eq!(legacy.list_material_groups().unwrap(), vec!["rust_metal"]);
    assert!(legacy.save_material_graph("material-01").is_err());
    // Insert legacy slot into a fresh draft.
    click(&mut legacy, 720, 88); // DISCARD DRAFT
    click(&mut legacy, 302, 90); // NEW
    click(&mut legacy, 1150, 612); // INSERT GROUP (slot 01)
    assert!(query_graph(&mut legacy).contains("0,image.solid"));
}

#[test]
fn linked_group_edits_propagate_deterministically_on_reload_and_fresh_load() {
    let dir = scratch_dir("matlib-propagate");
    let scene_before = dir.join("before.bssession");
    let scene_after = dir.join("after.bssession");

    // 1) Create `rust_metal`: external input `a` -> multiply(solid(0.4)) -> threshold(level=0.2)
    //    For grad(x) * 0.4 >= 0.2 <=> grad(x) >= 0.5 <=> x >= 32.
    let mut lib_editor = App::new_cpu_preview();
    lib_editor.set_material_library_dir(&dir);
    lib_editor
        .run_script_text(
            "graph_new
             graph_add image.gradient 0 0
             graph_add image.solid 0 100 0.4
             graph_add image.multiply 200 0
             graph_add image.threshold 400 0 0.2
             graph_connect 0 2 a
             graph_connect 1 2 b
             graph_connect 2 3 a
             graph_group_save rust_metal 1 2 3",
        )
        .unwrap();

    // Also create a nested group `layered_rust` referencing `rust_metal` + invert:
    //   grad -> rust_metal -> invert
    let mut nest_editor = App::new_cpu_preview();
    nest_editor.set_material_library_dir(&dir);
    nest_editor.run_script_text("graph_new").unwrap();
    let g_id = nest_editor
        .run_script_text("graph_group_insert rust_metal 0 0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let inv_id = nest_editor
        .run_script_text("graph_add image.invert 200 0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    nest_editor
        .run_script_text(&format!(
            "graph_connect {g_id} {inv_id} a
             graph_group_save layered_rust {g_id} {inv_id}"
        ))
        .unwrap();
    drop(nest_editor);

    // 2) Dependent project A uses `rust_metal` directly (and paints 1 stroke on top to verify
    //    paint override preservation during reload).
    let mut dep = App::new_cpu_preview();
    dep.set_material_library_dir(&dir);
    dep.run_script_text("graph_new").unwrap();
    let grad = dep
        .run_script_text("graph_add image.gradient 0 0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let grp = dep
        .run_script_text("graph_group_insert rust_metal 200 0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let solid = dep
        .run_script_text("graph_add image.solid 0 120 0.25")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let blend = dep
        .run_script_text("graph_add image.blend 400 0 0.0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let (in_ports, _) = query_ports(&mut dep, &grp);
    dep.run_script_text(&format!(
        "graph_connect {grad} {grp} {}
         graph_connect {grp} {blend} a
         graph_connect {solid} {blend} b
         graph_save dep_graph
         graph_assign {blend} {solid}",
        in_ports[0]
    ))
    .unwrap();
    assert_canvas_matches_luma(&dep, |x, _| {
        if gradient_luma(x) * 0.4_f32 >= 0.2_f32 {
            1.0
        } else {
            0.0
        }
    });
    dep.save_session_to_path(&scene_before).unwrap();
    let dep_tint = dep.workspace.interactive.paint.brush_color;

    // Paint a single override at corner (0, 0) with a distinct color.
    dep.execute_mode_ui_action(ModeUiAction::ImageCycleColor)
        .unwrap();
    dep.execute_mode_ui_action(ModeUiAction::ImagePaintStart { u: 0.0, v: 0.0 })
        .unwrap();
    dep.handle_event(E::ViewportPointerUp).unwrap();
    let painted_corner = dep.workspace.interactive.paint.pixels[0];
    let rev_before = {
        let db = &dep.workspace.context.doc.db;
        let src = db.get_by_uri("textures://hero/painted_albedo.png").unwrap();
        db.source_revision(src.id).unwrap()
    };

    // Dependent project B uses nested `layered_rust` (which wraps `rust_metal` -> invert).
    let mut dep_nested = App::new_cpu_preview();
    dep_nested.set_material_library_dir(&dir);
    dep_nested.run_script_text("graph_new").unwrap();
    let ng = dep_nested
        .run_script_text("graph_add image.gradient 0 0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let ngrp = dep_nested
        .run_script_text("graph_group_insert layered_rust 200 0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let nsolid = dep_nested
        .run_script_text("graph_add image.solid 0 120 0.25")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let nblend = dep_nested
        .run_script_text("graph_add image.blend 400 0 0.0")
        .unwrap()
        .queries
        .remove(0)
        .1;
    let (nested_ins, _) = query_ports(&mut dep_nested, &ngrp);
    dep_nested
        .run_script_text(&format!(
            "graph_connect {ng} {ngrp} {}
             graph_connect {ngrp} {nblend} a
             graph_connect {nsolid} {nblend} b
             graph_assign {nblend} {nsolid}",
            nested_ins[0]
        ))
        .unwrap();
    assert_canvas_matches_luma(&dep_nested, |x, _| {
        let inner = if gradient_luma(x) * 0.4_f32 >= 0.2_f32 {
            1.0
        } else {
            0.0
        };
        1.0 - inner
    });

    // Dependent project C holds a draft referencing `rust_metal`.
    let mut dep_draft = App::new_cpu_preview();
    dep_draft.set_material_library_dir(&dir);
    dep_draft.run_script_text("graph_load dep_graph").unwrap();

    // 3) Edit `rust_metal` in the library: change solid from 0.4 -> 0.8 and threshold level 0.2 -> 0.6.
    //    New predicate: grad(x) * 0.8 >= 0.6 <=> grad(x) >= 0.75 <=> x >= 48.
    lib_editor.run_script_text("graph_abort").unwrap();
    lib_editor
        .run_script_text("graph_group_load rust_metal")
        .unwrap();
    let loaded_group = query_graph(&mut lib_editor);
    let solid_id = loaded_group
        .lines()
        .find(|l| l.contains(",image.solid,"))
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .to_owned();
    let thresh_id = loaded_group
        .lines()
        .find(|l| l.contains(",image.threshold,"))
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .to_owned();
    lib_editor
        .run_script_text(&format!(
            "graph_set {solid_id} value 0.8
             graph_set {thresh_id} level 0.6
             graph_group_save rust_metal"
        ))
        .unwrap();
    drop(lib_editor);

    // 4a) Reload dependent project A -> unoverridden pixels update to new x >= 48 boundary,
    //     painted corner override stays intact, and AssetDb revision increments.
    dep.run_script_text("graph_reload").unwrap();
    let rev_after = {
        let db = &dep.workspace.context.doc.db;
        let src = db.get_by_uri("textures://hero/painted_albedo.png").unwrap();
        db.source_revision(src.id).unwrap()
    };
    assert_eq!(rev_after.version, rev_before.version + 1);
    assert_ne!(rev_after.payload_sha256, rev_before.payload_sha256);
    assert_eq!(dep.workspace.interactive.paint.pixels[0], painted_corner);
    // Check pixels well away from the (0,0) brush stroke (bottom half y >= 32).
    for y in 32..64 {
        for x in 0..64 {
            let expected = expected_rgba(
                if gradient_luma(x) * 0.8_f32 >= 0.6_f32 {
                    1.0
                } else {
                    0.0
                },
                dep_tint,
            );
            assert_eq!(
                dep.workspace.interactive.paint.pixels[y * 64 + x],
                expected,
                "post-reload pixel mismatch at ({x}, {y})"
            );
        }
    }
    // Save updated session and reopen -> succeeds with updated pixels.
    dep.save_session_to_path(&scene_after).unwrap();
    let mut reopened_after = App::new_cpu_preview();
    reopened_after.set_material_library_dir(&dir);
    reopened_after.load_session_from_path(&scene_after).unwrap();
    assert_eq!(
        reopened_after.workspace.interactive.paint.pixels,
        dep.workspace.interactive.paint.pixels
    );

    // 4b) Reopening the stale pre-edit `.bssession` fails closed (pinned payload_sha256 mismatch).
    let mut stale_open = App::new_cpu_preview();
    stale_open.set_material_library_dir(&dir);
    assert!(
        stale_open.load_session_from_path(&scene_before).is_err(),
        "pre-edit session with stale payload_sha256 must fail closed after linked group edit"
    );

    // 4c) Fresh session loading saved named graph `dep_graph` evaluates updated `rust_metal`.
    let mut fresh_named = App::new_cpu_preview();
    fresh_named.set_material_library_dir(&dir);
    fresh_named
        .run_script_text(&format!(
            "graph_load dep_graph
             graph_assign {blend} {solid}"
        ))
        .unwrap();
    assert_canvas_matches_luma(&fresh_named, |x, _| {
        if gradient_luma(x) * 0.8_f32 >= 0.6_f32 {
            1.0
        } else {
            0.0
        }
    });

    // 4d) Draft reload + assign also picks up updated `rust_metal`.
    dep_draft
        .run_script_text(&format!(
            "graph_reload
             graph_assign {blend} {solid}"
        ))
        .unwrap();
    assert_canvas_matches_luma(&dep_draft, |x, _| {
        if gradient_luma(x) * 0.8_f32 >= 0.6_f32 {
            1.0
        } else {
            0.0
        }
    });

    // 4e) Transitive propagation through nested linked group `layered_rust` -> `rust_metal`.
    dep_nested.reload_linked_material_groups().unwrap();
    assert_canvas_matches_luma(&dep_nested, |x, _| {
        let inner = if gradient_luma(x) * 0.8_f32 >= 0.6_f32 {
            1.0
        } else {
            0.0
        };
        1.0 - inner
    });

    // 4f) Fail-closed reload: corrupt `rust_metal.bsg` on disk -> live graph & pixels stay intact.
    let live_pixels_before_corrupt = fresh_named.workspace.interactive.paint.pixels.clone();
    let live_graph_before_corrupt = query_graph(&mut fresh_named);
    fs::write(
        dir.join("rust_metal.bsg"),
        "schema=1\nkind=subgraph\nnodes\n0,image.unknown,0,0\nedges\nexports\nout_0_out,0.out,out\n",
    )
    .unwrap();
    assert!(fresh_named.reload_linked_material_groups().is_err());
    assert_eq!(
        fresh_named.workspace.interactive.paint.pixels,
        live_pixels_before_corrupt
    );
    assert_eq!(query_graph(&mut fresh_named), live_graph_before_corrupt);
}

#[test]
fn fail_closed_node_caps_direct_and_expanded_and_dag_blowup() {
    let dir = scratch_dir("matlib-caps");
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&dir);

    // 1) Direct 64-node cap: 64 nodes succeed, 65th fails cleanly.
    app.run_script_text("graph_new").unwrap();
    for i in 0..64 {
        app.run_script_text(&format!("graph_add image.solid {} 0 0.5", i * 10))
            .unwrap();
    }
    let at_64 = query_graph(&mut app);
    assert!(
        app.run_script_text("graph_add image.solid 650 0 0.5")
            .is_err()
    );
    assert_eq!(query_graph(&mut app), at_64);
    app.run_script_text("graph_abort").unwrap();

    // 2) Linked-group expansion 64-node cap:
    //    Save `chunk20` (20 solid nodes) -> 3 inserts = 60 expanded nodes OK,
    //    4th insert = 80 > 64 rejected, then 4 direct nodes = 64 OK, 5th direct = 65 rejected.
    app.run_script_text("graph_new").unwrap();
    for i in 0..20 {
        app.run_script_text(&format!("graph_add image.solid {} 0 0.5", i * 10))
            .unwrap();
    }
    app.run_script_text("graph_group_save chunk20").unwrap();
    app.run_script_text("graph_abort").unwrap();

    app.run_script_text("graph_new").unwrap();
    for _ in 0..3 {
        app.run_script_text("graph_group_insert chunk20").unwrap();
    }
    let at_60_expanded = query_graph(&mut app);
    assert!(
        app.run_script_text("graph_group_insert chunk20").is_err(),
        "4th chunk20 (80 expanded nodes) must fail 64-node cap"
    );
    assert_eq!(query_graph(&mut app), at_60_expanded);
    for i in 0..4 {
        app.run_script_text(&format!("graph_add image.solid {} 100 0.5", i * 10))
            .unwrap();
    }
    let at_64_mixed = query_graph(&mut app);
    assert!(
        app.run_script_text("graph_add image.solid 50 100 0.5")
            .is_err(),
        "65th expanded node via direct add must fail 64-node cap"
    );
    assert_eq!(query_graph(&mut app), at_64_mixed);
    app.run_script_text("graph_abort").unwrap();

    // 3) Nested DAG blowup: leaf8 (8 nodes) -> mid24 (3x leaf8 = 24) -> top72 (3x mid24 = 72 > 64).
    app.run_script_text("graph_new").unwrap();
    for i in 0..8 {
        app.run_script_text(&format!("graph_add image.solid {} 0 0.5", i * 10))
            .unwrap();
    }
    app.run_script_text("graph_group_save leaf8").unwrap();
    app.run_script_text("graph_abort").unwrap();

    app.run_script_text("graph_new").unwrap();
    for _ in 0..3 {
        app.run_script_text("graph_group_insert leaf8").unwrap();
    }
    app.run_script_text("graph_group_save mid24").unwrap();
    app.run_script_text("graph_abort").unwrap();

    app.run_script_text("graph_new").unwrap();
    app.run_script_text("graph_group_insert mid24").unwrap();
    app.run_script_text("graph_group_insert mid24").unwrap();
    assert!(
        app.run_script_text("graph_group_insert mid24").is_err(),
        "3x mid24 = 72 expanded nodes must fail closed"
    );
    app.run_script_text("graph_abort").unwrap();

    // Also test hand-crafted on-disk `top72.bsg` (3x mid24) is rejected on insert & load.
    fs::write(
        dir.join("top72.bsg"),
        "schema=1\nkind=subgraph\nnodes\n\
         0,asset/mid24.bsg,0,0,instance=0\n\
         1,asset/mid24.bsg,100,0,instance=1\n\
         2,asset/mid24.bsg,200,0,instance=2\n\
         edges\n\
         exports\n\
         out_0,0.out_0_out,out\n",
    )
    .unwrap();
    app.run_script_text("graph_new").unwrap();
    assert!(app.run_script_text("graph_group_insert top72").is_err());
    app.run_script_text("graph_abort").unwrap();
    assert!(app.run_script_text("graph_group_load top72").is_err());

    // 4) Crafted `.bsgraph` with 65 direct nodes fails closed.
    let mut big_graph = String::from("schema=1\nkind=graph\nnodes\n");
    for i in 0..65 {
        big_graph.push_str(&format!(
            "{i},image.solid,{i},0,width=64,height=64,value=0.5\n"
        ));
    }
    big_graph.push_str("edges\n");
    fs::write(dir.join("too_many.bsgraph"), &big_graph).unwrap();
    assert!(app.load_material_graph_draft("too_many").is_err());
}

#[test]
fn fail_closed_size_cap_unknown_kinds_cycles_invalid_names_and_symlinks() {
    let dir = scratch_dir("matlib-security");
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&dir);

    // Prepare one valid group `good_grp` for reference tests.
    app.run_script_text(
        "graph_new
         graph_add image.solid 0 0 0.5
         graph_group_save good_grp
         graph_save good_graph
         graph_abort",
    )
    .unwrap();
    let valid_bsg = fs::read_to_string(dir.join("good_grp.bsg")).unwrap();
    let valid_bsgraph = fs::read_to_string(dir.join("good_graph.bsgraph")).unwrap();

    // 1) 16 KiB size cap on `.bsg` and `.bsgraph`.
    fs::write(
        dir.join("oversized.bsg"),
        format!("{valid_bsg}{}", "x".repeat(16 * 1024)),
    )
    .unwrap();
    fs::write(
        dir.join("oversized.bsgraph"),
        format!("{valid_bsgraph}{}", "x".repeat(16 * 1024)),
    )
    .unwrap();
    app.run_script_text("graph_new").unwrap();
    assert!(app.run_script_text("graph_group_insert oversized").is_err());
    app.run_script_text("graph_abort").unwrap();
    assert!(app.load_material_group_draft("oversized").is_err());
    assert!(app.load_material_graph_draft("oversized").is_err());

    // 2) Invalid / unknown node kinds (script + on-disk files).
    app.run_script_text("graph_new").unwrap();
    for bad in [
        "graph_add image.unknown 0 0",
        "graph_add scalar.const 0 0 1",
        "graph_add asset/good_grp.bsg 0 0",
        "graph_add ../evil 0 0",
    ] {
        assert!(app.run_script_text(bad).is_err(), "accepted {bad}");
    }
    app.run_script_text("graph_abort").unwrap();

    for (fname, content) in [
        (
            "bad_kind.bsg",
            valid_bsg.replace("image.solid", "image.unknown"),
        ),
        (
            "bad_scalar.bsg",
            "schema=1\nkind=subgraph\nnodes\n0,scalar.const,0,0,value=1\nedges\nexports\nout_0_out,0.out,out\n"
                .to_owned(),
        ),
        (
            "bad_dim.bsg",
            valid_bsg.replace("width=64", "width=128"),
        ),
        (
            "bad_val.bsg",
            valid_bsg.replace("value=0.5", "value=1.5"),
        ),
    ] {
        fs::write(dir.join(fname), content).unwrap();
        let stem = fname.strip_suffix(".bsg").unwrap();
        app.run_script_text("graph_new").unwrap();
        assert!(
            app.insert_linked_material_group(stem, None).is_err(),
            "inserted invalid {fname}"
        );
        app.run_script_text("graph_abort").unwrap();
        assert!(
            app.load_material_group_draft(stem).is_err(),
            "loaded invalid {fname}"
        );
    }
    fs::write(
        dir.join("bad_kind.bsgraph"),
        valid_bsgraph.replace("image.solid", "image.unknown"),
    )
    .unwrap();
    assert!(app.load_material_graph_draft("bad_kind").is_err());

    // 3) Cycle rejection:
    // 3a) Direct wire cycle in draft.
    app.run_script_text(
        "graph_new
         graph_add image.invert 0 0
         graph_add image.invert 200 0
         graph_connect 0 1 a",
    )
    .unwrap();
    let before_cycle = query_graph(&mut app);
    assert!(app.run_script_text("graph_connect 1 0 a").is_err());
    assert_eq!(query_graph(&mut app), before_cycle);
    app.run_script_text("graph_abort").unwrap();

    // 3b) Self-referencing linked group: attempt to save `cyc_self` containing `cyc_self`.
    app.run_script_text(
        "graph_new
         graph_add image.solid 0 0 0.5
         graph_group_save cyc_self
         graph_abort",
    )
    .unwrap();
    let orig_self = fs::read_to_string(dir.join("cyc_self.bsg")).unwrap();
    app.run_script_text(
        "graph_group_load cyc_self
         graph_group_insert cyc_self",
    )
    .unwrap();
    assert!(
        app.run_script_text("graph_group_save cyc_self").is_err(),
        "self-referencing group save must fail closed"
    );
    assert_eq!(
        fs::read_to_string(dir.join("cyc_self.bsg")).unwrap(),
        orig_self,
        "failed self-cycle save must not overwrite original file"
    );
    app.run_script_text("graph_abort").unwrap();

    // 3c) Mutual cycle A -> B -> A via save:
    app.run_script_text(
        "graph_new
         graph_add image.solid 0 0 0.5
         graph_group_save cyc_b
         graph_abort
         graph_new
         graph_group_insert cyc_b
         graph_group_save cyc_a
         graph_abort",
    )
    .unwrap();
    let orig_b = fs::read_to_string(dir.join("cyc_b.bsg")).unwrap();
    app.run_script_text(
        "graph_group_load cyc_b
         graph_group_insert cyc_a",
    )
    .unwrap();
    assert!(
        app.run_script_text("graph_group_save cyc_b").is_err(),
        "mutual cycle A->B->A save must fail closed"
    );
    assert_eq!(
        fs::read_to_string(dir.join("cyc_b.bsg")).unwrap(),
        orig_b,
        "failed mutual-cycle save must not overwrite cyc_b.bsg"
    );
    app.run_script_text("graph_abort").unwrap();

    // 3d) Hand-crafted on-disk cycles (self and A<->B) rejected on insert & load.
    fs::write(
        dir.join("disk_self.bsg"),
        "schema=1\nkind=subgraph\nnodes\n0,asset/disk_self.bsg,0,0,instance=0\nedges\nexports\nout_0,0.out_0,out\n",
    )
    .unwrap();
    fs::write(
        dir.join("disk_a.bsg"),
        "schema=1\nkind=subgraph\nnodes\n0,asset/disk_b.bsg,0,0,instance=0\nedges\nexports\nout_0,0.out_0,out\n",
    )
    .unwrap();
    fs::write(
        dir.join("disk_b.bsg"),
        "schema=1\nkind=subgraph\nnodes\n0,asset/disk_a.bsg,0,0,instance=0\nedges\nexports\nout_0,0.out_0,out\n",
    )
    .unwrap();
    for cyc in ["disk_self", "disk_a", "disk_b"] {
        app.run_script_text("graph_new").unwrap();
        assert!(
            app.insert_linked_material_group(cyc, None).is_err(),
            "inserted cyclic {cyc}"
        );
        app.run_script_text("graph_abort").unwrap();
        assert!(
            app.load_material_group_draft(cyc).is_err(),
            "loaded cyclic {cyc}"
        );
    }

    // 4) Invalid group and graph names (empty, traversal, separators, control/NUL, reserved, etc.).
    let overlong = "a".repeat(65);
    let bad_names: Vec<&str> = vec![
        "",
        ".",
        "..",
        "../foo",
        "foo/../bar",
        "/abs",
        "\\abs",
        "a/b",
        "a\\b",
        "C:drive",
        "foo\0bar",
        "foo\nbar",
        "foo\tbar",
        "foo bar",
        "-leading",
        "foo.bsg",
        "a=b",
        "café",
        "con",
        "NUL",
        "aux",
        "com1",
        "lpt9",
        overlong.as_str(),
    ];
    app.run_script_text(
        "graph_new
         graph_add image.solid 0 0 0.5",
    )
    .unwrap();
    for bad in &bad_names {
        assert!(
            app.save_material_group(bad, &[NodeId(0)]).is_err(),
            "save_material_group accepted {bad:?}"
        );
        assert!(
            app.insert_linked_material_group(bad, None).is_err(),
            "insert_linked_material_group accepted {bad:?}"
        );
        assert!(
            app.save_material_graph(bad).is_err(),
            "save_material_graph accepted {bad:?}"
        );
    }
    app.run_script_text("graph_abort").unwrap();
    for bad in &bad_names {
        assert!(
            app.load_material_group_draft(bad).is_err(),
            "load_material_group_draft accepted {bad:?}"
        );
        assert!(
            app.load_material_graph_draft(bad).is_err(),
            "load_material_graph_draft accepted {bad:?}"
        );
    }

    // 5) Symlinks rejected fail-closed on list, read, insert, load, and save.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(dir.join("good_grp.bsg"), dir.join("link_grp.bsg")).unwrap();
        symlink(
            dir.join("good_graph.bsgraph"),
            dir.join("link_graph.bsgraph"),
        )
        .unwrap();
        assert!(
            !app.list_material_groups()
                .unwrap()
                .iter()
                .any(|n| n == "link_grp")
        );
        assert!(
            !app.list_material_graphs()
                .unwrap()
                .iter()
                .any(|n| n == "link_graph")
        );
        assert!(app.load_material_group_draft("link_grp").is_err());
        assert!(app.load_material_graph_draft("link_graph").is_err());
        app.run_script_text(
            "graph_new
             graph_add image.solid 0 0 0.5",
        )
        .unwrap();
        assert!(app.insert_linked_material_group("link_grp", None).is_err());
        assert!(app.save_material_group("link_grp", &[NodeId(0)]).is_err());
        assert!(app.save_material_graph("link_graph").is_err());
        app.run_script_text("graph_abort").unwrap();
    }
}

fn write_solid_bsg(dir: &Path, stem: &str, value: &str) {
    let text = format!(
        "schema=1\nkind=subgraph\nnodes\n\
         0,image.solid,0,0,width=64;height=64;value={value}\n\
         edges\n\
         exports\n\
         out_0_out,0.out,out\n"
    );
    fs::write(dir.join(format!("{stem}.bsg")), text).unwrap();
}

#[test]
fn exponential_diamond_dags_rejected_quickly_before_subgraph_traversal() {
    let dir = scratch_dir("matlib-diamond-dag");
    let budget = Duration::from_millis(100);

    // 1) Wide bounded-depth diamond DAG (depth == MAX_DEPTH == 8, 71 valid canonical `.bsg`
    //    files, 10^7 paths in non-memoized `nodegraph::subgraph::detect()`).
    for i in 0..10 {
        write_solid_bsg(&dir, &format!("w7_{i}"), "0.5");
    }
    for layer in (1..=6).rev() {
        let child_export = if layer == 6 { "out_0_out" } else { "out_0" };
        let mut body = String::from("schema=1\nkind=subgraph\nnodes\n");
        for j in 0..10 {
            body.push_str(&format!(
                "{j},asset/w{}_{j}.bsg,{},0,instance=0\n",
                layer + 1,
                j * 100
            ));
        }
        body.push_str(&format!("edges\nexports\nout_0,0.{child_export},out\n"));
        for i in 0..10 {
            fs::write(dir.join(format!("w{layer}_{i}.bsg")), &body).unwrap();
        }
    }
    let mut wide_root = String::from("schema=1\nkind=subgraph\nnodes\n");
    for j in 0..10 {
        wide_root.push_str(&format!("{j},asset/w1_{j}.bsg,{},0,instance=0\n", j * 100));
    }
    wide_root.push_str("edges\nexports\nout_0,0.out_0,out\n");
    fs::write(dir.join("w0.bsg"), &wide_root).unwrap();

    let wide_graph_text = "schema=1\nkind=graph\nnodes\n\
        0,asset/w0.bsg,0,0,instance=0\n\
        1,image.solid,0,100,width=64;height=64;value=0.5\n\
        2,image.blend,200,0,factor=0\n\
        edges\n\
        0.out_0,2.a\n\
        1.out,2.b\n";
    fs::write(dir.join("wide_graph.bsgraph"), wide_graph_text).unwrap();

    // 2) Deep binary diamond DAG (depth 28, 2x fanout per level -> 2^28 paths).
    write_solid_bsg(&dir, "d28_a", "0.5");
    write_solid_bsg(&dir, "d28_b", "0.5");
    for layer in (1..=27).rev() {
        let child_export = if layer == 27 { "out_0_out" } else { "out_0" };
        let body = format!(
            "schema=1\nkind=subgraph\nnodes\n\
             0,asset/d{:02}_a.bsg,0,0,instance=0\n\
             1,asset/d{:02}_b.bsg,100,0,instance=0\n\
             edges\n\
             exports\n\
             out_0,0.{child_export},out\n",
            layer + 1,
            layer + 1
        );
        fs::write(dir.join(format!("d{layer:02}_a.bsg")), &body).unwrap();
        fs::write(dir.join(format!("d{layer:02}_b.bsg")), &body).unwrap();
    }
    let deep_root = "schema=1\nkind=subgraph\nnodes\n\
        0,asset/d01_a.bsg,0,0,instance=0\n\
        1,asset/d01_b.bsg,100,0,instance=0\n\
        edges\n\
        exports\n\
        out_0,0.out_0,out\n";
    fs::write(dir.join("d00.bsg"), deep_root).unwrap();

    let deep_graph_text = "schema=1\nkind=graph\nnodes\n\
        0,asset/d00.bsg,0,0,instance=0\n\
        1,image.solid,0,100,width=64;height=64;value=0.5\n\
        2,image.blend,200,0,factor=0\n\
        edges\n\
        0.out_0,2.a\n\
        1.out,2.b\n";
    fs::write(dir.join("deep_graph.bsgraph"), deep_graph_text).unwrap();

    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(&dir);

    for (label, graph_text, group_name, graph_name) in [
        ("wide_10e7_dag", wide_graph_text, "w0", "wide_graph"),
        ("deep_2e28_dag", deep_graph_text, "d00", "deep_graph"),
    ] {
        let t0 = Instant::now();
        assert!(
            ProceduralTextureGraph::open_graph_in_dir(graph_text, &dir).is_err(),
            "{label}: open_graph_in_dir must reject"
        );
        assert!(
            t0.elapsed() < budget,
            "{label}: open_graph_in_dir took {:?}",
            t0.elapsed()
        );

        let t0 = Instant::now();
        assert!(
            ProceduralTextureGraph::authored_in_dir(graph_text, NodeId(2), NodeId(1), &dir)
                .is_err(),
            "{label}: authored_in_dir must reject"
        );
        assert!(
            t0.elapsed() < budget,
            "{label}: authored_in_dir took {:?}",
            t0.elapsed()
        );

        app.run_script_text("graph_new").unwrap();
        let t0 = Instant::now();
        assert!(
            app.insert_linked_material_group(group_name, None).is_err(),
            "{label}: insert_linked_group must reject"
        );
        assert!(
            t0.elapsed() < budget,
            "{label}: insert_linked_group took {:?}",
            t0.elapsed()
        );
        app.run_script_text("graph_abort").unwrap();

        let t0 = Instant::now();
        assert!(
            app.load_material_group_draft(group_name).is_err(),
            "{label}: load_named_group_as_draft must reject"
        );
        assert!(
            t0.elapsed() < budget,
            "{label}: load_named_group_as_draft took {:?}",
            t0.elapsed()
        );

        let t0 = Instant::now();
        assert!(
            app.load_material_graph_draft(graph_name).is_err(),
            "{label}: load_named_graph_as_draft must reject"
        );
        assert!(
            t0.elapsed() < budget,
            "{label}: load_named_graph_as_draft took {:?}",
            t0.elapsed()
        );
    }

    // 3) `save_named_group`, `expanded_node_count` (via `graph_add`), and `reload` when an
    //    already-referenced group on disk is replaced with the 10^7-path diamond DAG.
    write_solid_bsg(&dir, "swap_target", "0.5");
    app.run_script_text(
        "graph_new
         graph_group_insert swap_target 0 0",
    )
    .unwrap();
    // Overwrite `swap_target.bsg` on disk with the wide 10^7-path diamond DAG root.
    fs::write(dir.join("swap_target.bsg"), &wide_root).unwrap();

    let t0 = Instant::now();
    assert!(
        app.save_material_group("wrapped_wide", &[NodeId(0)])
            .is_err(),
        "save_named_group must reject swapped diamond DAG"
    );
    assert!(
        t0.elapsed() < budget,
        "save_named_group took {:?}",
        t0.elapsed()
    );

    let t0 = Instant::now();
    assert!(
        app.run_script_text("graph_add image.solid 100 0 0.5")
            .is_err(),
        "graph_add expanded_node_count must reject swapped diamond DAG"
    );
    assert!(t0.elapsed() < budget, "graph_add took {:?}", t0.elapsed());

    let t0 = Instant::now();
    assert!(
        app.reload_linked_material_groups().is_err(),
        "reload must reject swapped diamond DAG"
    );
    assert!(t0.elapsed() < budget, "reload took {:?}", t0.elapsed());
    app.run_script_text("graph_abort").unwrap();

    // 4) Depth boundary sanity: exact MAX_DEPTH == 8 linear chain succeeds, depth 9 fails.
    write_solid_bsg(&dir, "chain_8", "0.5");
    for level in (1..=7).rev() {
        let child_export = if level == 7 { "out_0_out" } else { "out_0" };
        let body = format!(
            "schema=1\nkind=subgraph\nnodes\n\
             0,asset/chain_{}.bsg,0,0,instance=0\n\
             edges\n\
             exports\n\
             out_0,0.{child_export},out\n",
            level + 1
        );
        fs::write(dir.join(format!("chain_{level}.bsg")), body).unwrap();
    }
    let chain_9 = "schema=1\nkind=subgraph\nnodes\n\
        0,asset/chain_1.bsg,0,0,instance=0\n\
        edges\n\
        exports\n\
        out_0,0.out_0,out\n";
    fs::write(dir.join("chain_0.bsg"), chain_9).unwrap();

    let chain_8_graph = "schema=1\nkind=graph\nnodes\n\
        0,asset/chain_1.bsg,0,0,instance=0\n\
        1,image.solid,0,100,width=64;height=64;value=0.5\n\
        2,image.blend,200,0,factor=0\n\
        edges\n\
        0.out_0,2.a\n\
        1.out,2.b\n";
    let chain_9_graph = chain_8_graph.replace("chain_1.bsg", "chain_0.bsg");
    assert!(
        ProceduralTextureGraph::open_graph_in_dir(chain_8_graph, &dir).is_ok(),
        "depth-8 chain must be accepted"
    );
    assert!(
        ProceduralTextureGraph::open_graph_in_dir(&chain_9_graph, &dir).is_err(),
        "depth-9 chain must be rejected"
    );
}

#[test]
fn dir_explicit_open_and_authored_ignore_and_preserve_thread_local_library_dir() {
    let dir_a = scratch_dir("matlib-explicit-a");
    let dir_b = scratch_dir("matlib-explicit-b");
    let empty_dir = scratch_dir("matlib-explicit-empty");

    // Two directories with the same group name `tint_grp.bsg` producing distinct lumas.
    write_solid_bsg(&dir_a, "tint_grp", "0.25");
    write_solid_bsg(&dir_b, "tint_grp", "0.85");

    let graph_text = "schema=1\nkind=graph\nnodes\n\
        0,asset/tint_grp.bsg,0,0,instance=0\n\
        1,image.solid,0,100,width=64;height=64;value=0.1\n\
        2,image.blend,200,0,factor=0\n\
        edges\n\
        0.out_0_out,2.a\n\
        1.out,2.b\n";
    let tint = [200, 150, 100, 255];

    // 1) Fresh thread where `ACTIVE_LIBRARY_DIR` is guaranteed unset (`None`).
    let dir_a_thread = dir_a.clone();
    let dir_b_thread = dir_b.clone();
    let empty_thread = empty_dir.clone();
    std::thread::spawn(move || {
        let doc_a = ProceduralTextureGraph::open_graph_in_dir(graph_text, &dir_a_thread)
            .expect("open_graph_in_dir succeeds on fresh thread with unset TLS");
        assert!(doc_a.write().unwrap().contains("asset/tint_grp.bsg"));

        let mut ptg_a = ProceduralTextureGraph::authored_in_dir(
            graph_text,
            NodeId(2),
            NodeId(1),
            &dir_a_thread,
        )
        .expect("authored_in_dir succeeds on fresh thread with unset TLS");
        let pixels_a = ptg_a.evaluate_rgba(tint).unwrap();
        assert_eq!(pixels_a, vec![expected_rgba(0.25, tint); 64 * 64]);

        // Unset TLS must not have been mutated to `dir_a_thread`.
        let untouched = App::new_cpu_preview();
        assert_ne!(untouched.material_library_dir(), dir_a_thread);

        // 2) Point `ACTIVE_LIBRARY_DIR` at `dir_b_thread`, then resolve from `dir_a_thread`
        //    and `empty_thread` to prove zero TLS reliance and zero TLS mutation.
        let mut other_app = App::new_cpu_preview();
        other_app.set_material_library_dir(&dir_b_thread);

        let doc_a2 = ProceduralTextureGraph::open_graph_in_dir(graph_text, &dir_a_thread)
            .expect("open_graph_in_dir uses explicit dir_a despite TLS pointing to dir_b");
        assert!(doc_a2.write().unwrap().contains("asset/tint_grp.bsg"));

        let mut ptg_a2 = ProceduralTextureGraph::authored_in_dir(
            graph_text,
            NodeId(2),
            NodeId(1),
            &dir_a_thread,
        )
        .expect("authored_in_dir uses explicit dir_a despite TLS pointing to dir_b");
        assert_eq!(
            ptg_a2.evaluate_rgba(tint).unwrap(),
            vec![expected_rgba(0.25, tint); 64 * 64]
        );

        let mut ptg_b = ProceduralTextureGraph::authored_in_dir(
            graph_text,
            NodeId(2),
            NodeId(1),
            &dir_b_thread,
        )
        .expect("authored_in_dir resolves explicit dir_b");
        assert_eq!(
            ptg_b.evaluate_rgba(tint).unwrap(),
            vec![expected_rgba(0.85, tint); 64 * 64]
        );

        // Empty explicit dir must fail closed (never fall back to TLS `dir_b_thread`).
        assert!(ProceduralTextureGraph::open_graph_in_dir(graph_text, &empty_thread).is_err());
        assert!(
            ProceduralTextureGraph::authored_in_dir(
                graph_text,
                NodeId(2),
                NodeId(1),
                &empty_thread,
            )
            .is_err()
        );

        // TLS must still point at `dir_b_thread` (never mutated by dir-explicit calls).
        let after = App::new_cpu_preview();
        assert_eq!(after.material_library_dir(), dir_b_thread);
    })
    .join()
    .expect("fresh thread test must not panic");
}

/// Builds a linked-group material in `dir`, saves `dir/project.bssession` and
/// returns the committed canvas. `scale`/`bias` define the `rust_metal` group
/// (`gradient * scale + bias`).
fn author_linked_project(dir: &Path, scale: f32, bias: f32) -> Vec<[u8; 4]> {
    let mut app = App::new_cpu_preview();
    app.set_material_library_dir(dir);
    app.run_script_text(&format!(
        "graph_new
         graph_add image.gradient 0 0
         graph_add image.solid 0 100 {scale}
         graph_add image.multiply 200 0
         graph_add image.solid 200 100 {bias}
         graph_add image.add 400 0
         graph_connect 0 2 a
         graph_connect 1 2 b
         graph_connect 2 4 a
         graph_connect 3 4 b
         graph_group_save rust_metal 1 2 3 4
         graph_abort
         graph_new"
    ))
    .unwrap();
    let mut add = |line: &str| app.run_script_text(line).unwrap().queries.remove(0).1;
    let grad = add("graph_add image.gradient 0 0");
    let grp = add("graph_group_insert rust_metal 200 0");
    let solid = add("graph_add image.solid 0 120 0.25");
    let blend = add("graph_add image.blend 400 0 0.0");
    let (in_ports, _) = query_ports(&mut app, &grp);
    app.run_script_text(&format!(
        "graph_connect {grad} {grp} {}
         graph_connect {grp} {blend} a
         graph_connect {solid} {blend} b
         graph_assign {blend} {solid}",
        in_ports[0]
    ))
    .unwrap();
    assert_canvas_matches_luma(&app, |x, _| gradient_luma(x) * scale + bias);
    app.save_session_to_path(&dir.join("project.bssession"))
        .unwrap();
    app.workspace.interactive.paint.pixels.clone()
}

/// HR-IW1-C blocker #1: a saved `.bssession` that references a linked `.bsg`
/// group must reopen cold, in a fresh app on a fresh thread, without any prior
/// `set_material_library_dir`. The group resolves from the project's folder,
/// not from whatever library the thread last selected.
#[test]
fn cold_bssession_reopen_resolves_linked_group_from_project_folder() {
    let dir = scratch_dir("matlib-cold-reopen");
    let decoy = scratch_dir("matlib-cold-decoy");

    let author_dir = dir.clone();
    let expected = std::thread::spawn(move || author_linked_project(&author_dir, 0.5, 0.1))
        .join()
        .expect("authoring thread must not panic");
    // A different `rust_metal` (gradient * 0.25 + 0.3) in another folder.
    let decoy_dir = decoy.clone();
    let decoy_pixels = std::thread::spawn(move || author_linked_project(&decoy_dir, 0.25, 0.3))
        .join()
        .expect("decoy thread must not panic");
    assert_ne!(expected, decoy_pixels);

    // 1) Cold open: fresh thread (library thread-local unset), fresh app,
    //    no `set_material_library_dir`.
    let cold_dir = dir.clone();
    let cold_expected = expected.clone();
    std::thread::spawn(move || {
        let scene = cold_dir.join("project.bssession");
        let mut app = App::new_cpu_preview();
        app.load_session_from_path(&scene)
            .expect("cold reopen of a linked-group project must succeed");
        assert_canvas_matches_luma(&app, |x, _| gradient_luma(x) * 0.5 + 0.1);
        assert_eq!(app.workspace.interactive.paint.pixels, cold_expected);
        assert!(query_graph(&mut app).contains("asset/rust_metal.bsg"));
        assert_eq!(app.material_library_dir(), cold_dir.canonical().unwrap());
        // Reload re-resolves from the same project folder.
        app.reload_linked_material_groups().unwrap();
        assert_eq!(app.workspace.interactive.paint.pixels, cold_expected);
    })
    .join()
    .expect("cold reopen thread must not panic");

    // 2) A library selected for another folder must not leak into the load.
    let stale_dir = dir.clone();
    let stale_decoy = decoy.clone();
    std::thread::spawn(move || {
        let mut other = App::new_cpu_preview();
        other.set_material_library_dir(&stale_decoy);
        let mut app = App::new_cpu_preview();
        app.load_session_from_path(&stale_dir.join("project.bssession"))
            .expect("reopen with a stale library selection must succeed");
        assert_canvas_matches_luma(&app, |x, _| gradient_luma(x) * 0.5 + 0.1);
        assert_eq!(app.workspace.interactive.paint.pixels, expected);
    })
    .join()
    .expect("stale-library thread must not panic");

    // 3) Without the group beside the project, the cold open fails closed.
    let orphan = scratch_dir("matlib-cold-orphan");
    fs::copy(
        dir.join("project.bssession"),
        orphan.join("project.bssession"),
    )
    .unwrap();
    std::thread::spawn(move || {
        let mut app = App::new_cpu_preview();
        let before = app.workspace.interactive.paint.pixels.clone();
        assert!(
            app.load_session_from_path(&orphan.join("project.bssession"))
                .is_err()
        );
        assert_eq!(app.workspace.interactive.paint.pixels, before);
    })
    .join()
    .expect("orphan thread must not panic");
}
