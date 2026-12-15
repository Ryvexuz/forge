use desktop_studio::{DesktopStudioApp as App, studio_shell::StudioId, win32_host::HostEvent as E};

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

fn graph(app: &mut App) -> String {
    app.run_script_text("query graph")
        .unwrap()
        .queries
        .remove(0)
        .1
}

fn draft(app: &mut App) {
    app.select_studio(StudioId::ImageTexture);
    click(app, 80, 283); // Material Graph
    click(app, 302, 90); // New
    assert_eq!(
        graph(app),
        "schema=1\nkind=graph\nnodes\nedges\n",
        "New must open a blank draft"
    );
}

#[test]
fn wire_rewire_and_reject_a_cycle_without_losing_the_live_canvas() {
    let mut app = App::new_cpu_preview();
    let initial = app.workspace.interactive.paint.pixels.clone();
    draft(&mut app);
    click(&mut app, 80, 150); // Gradient
    click(&mut app, 190, 150); // Solid
    click(&mut app, 300, 150); // Blend
    click(&mut app, 184, 262); // 0.out
    click(&mut app, 504, 248); // 2.a
    click(&mut app, 396, 262); // 1.out
    click(&mut app, 504, 276); // 2.b
    let wired = graph(&mut app);
    assert!(wired.contains("0.out,2.a\n1.out,2.b\n"), "{wired}");
    click(&mut app, 396, 262);
    click(&mut app, 504, 248); // Replace 2.a
    assert!(graph(&mut app).contains("1.out,2.a"));
    click(&mut app, 1080, 475); // Unused gradient prevents assignment
    assert!(
        app.mode_status.contains("every node"),
        "{}",
        app.mode_status
    );
    assert_eq!(app.workspace.interactive.paint.pixels, initial);
    click(&mut app, 496, 90); // Undo rewire
    assert_eq!(graph(&mut app), wired);
    click(&mut app, 1080, 475); // Assign
    let painted = app.workspace.interactive.paint.pixels.clone();
    assert_ne!(painted, initial);
    let live = app.capture_project().unwrap().to_text();
    click(&mut app, 608, 262);
    click(&mut app, 504, 248); // Output back to its own A
    assert!(app.mode_status.contains("Cycle"), "{}", app.mode_status);
    assert_eq!(graph(&mut app), wired);
    assert_eq!(app.workspace.interactive.paint.pixels, painted);
    assert_eq!(app.capture_project().unwrap().to_text(), live);
}

use std::{fs, path::PathBuf};

fn project() -> PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = foundation::native::resolve_scratch_dir(None)
        .join(format!("graph-panel-{}-{unique}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join("panel.bssession")
}

fn snapshot(app: &mut App, path: &std::path::Path) {
    app.step_and_render().unwrap();
    let pixels = app.framebuffer().pixels();
    // Read back the full preview at its on-screen position, including the last texel.
    for (i, &[r, g, b, _]) in app.workspace.interactive.paint.pixels.iter().enumerate() {
        let expected = desktop_studio::viewport::rgb(r, g, b);
        let pos = (165 + 2 * (i / 64)) * 1280 + 930 + 2 * (i % 64);
        assert_eq!(
            [
                pixels[pos],
                pixels[pos + 1],
                pixels[pos + 1280],
                pixels[pos + 1281]
            ],
            [expected; 4],
            "texel {i}"
        );
    }
    let mut data = b"P6\n1280 720\n255\n".to_vec();
    for pixel in pixels {
        data.extend_from_slice(&pixel.to_be_bytes()[1..]);
    }
    fs::write(path, data).unwrap();
}

#[test]
fn reuse_open_sockets_in_a_new_editor_and_undo_the_whole_group() {
    let scene = project();
    let file = scene.with_file_name("material-01.bsgraph");
    let mut app = App::new_cpu_preview();
    app.save_session_to_path(&scene).unwrap();
    app.load_session_from_path(&scene).unwrap();
    draft(&mut app);
    click(&mut app, 80, 150); // gradient #0
    click(&mut app, 430, 150); // invert #1
    click(&mut app, 191, 150); // solid #2
    click(&mut app, 300, 150); // blend #3
    for (from, to, y) in [(184, 292, 248), (396, 716, 248), (608, 716, 276)] {
        click(&mut app, from, 262);
        click(&mut app, to, y);
    }
    for x in [414, 626, 838] {
        click(&mut app, x, 222);
    }
    click(&mut app, 990, 612); // save group, leaving gradient outside
    let group = fs::read_to_string(&file).unwrap();
    assert!(group.starts_with("schema=1\nkind=subgraph\n"));
    assert!(
        group.contains("in_1_a,1.a,in\n") && group.contains("out_3_out,3.out,out\n"),
        "{group}"
    );
    assert!(!group.contains("gradient"));
    click(&mut app, 414, 222);
    click(&mut app, 990, 612);
    assert!(
        app.mode_status.contains("slot in use"),
        "{}",
        app.mode_status
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), group);
    click(&mut app, 1080, 475);
    let expected = app.workspace.interactive.paint.pixels.clone();
    app.save_session_to_path(&scene).unwrap();
    snapshot(&mut app, &scene.with_extension("live.ppm"));
    drop(app);

    let mut editor = App::new_cpu_preview();
    editor.load_session_from_path(&scene).unwrap();
    assert_eq!(editor.workspace.interactive.paint.pixels, expected);
    draft(&mut editor);
    let empty = graph(&mut editor);
    click(&mut editor, 1150, 612); // insert, remap 1..3 to 0..2
    let inserted = graph(&mut editor);
    assert!(
        inserted.contains("0,image.invert") && inserted.contains("0.out,2.a\n1.out,2.b\n"),
        "{inserted}"
    );
    assert!(!inserted.contains("gradient"));
    click(&mut editor, 496, 90);
    assert_eq!(graph(&mut editor), empty);
    click(&mut editor, 589, 90);
    assert_eq!(graph(&mut editor), inserted);
    click(&mut editor, 1080, 475);
    assert!(
        editor.mode_status.contains("unconnected input"),
        "{}",
        editor.mode_status
    );
    assert_eq!(editor.workspace.interactive.paint.pixels, expected);
    click(&mut editor, 80, 150); // Gradient #3 replaces the external input
    click(&mut editor, 820, 262);
    click(&mut editor, 80, 248);
    snapshot(&mut editor, &scene.with_extension("draft.ppm"));
    // Last connection selected the invert node. The entire grayscale
    // preview must be the complement of the 64 pixel-centre samples.
    for y in 0..128 {
        for x in 0..128 {
            let value = ((127 - 2 * (x / 2)) * 255 + 64) / 128;
            assert_eq!(
                editor.framebuffer().pixels()[(165 + y) * 1280 + 1098 + x],
                0xff000000 | (value as u32 * 0x010101)
            );
        }
    }
    let ready = graph(&mut editor);
    let locations: std::collections::BTreeSet<_> = ready
        .lines()
        .filter(|line| line.contains(",image."))
        .map(|line| line.split(',').skip(2).take(2).collect::<Vec<_>>())
        .collect();
    assert_eq!(
        locations.len(),
        4,
        "overlapping nodes in the saved document: {ready}"
    );
    click(&mut editor, 646, 150); // remove invert along with both wires
    let removed = graph(&mut editor);
    assert!(!removed.contains("image.invert") && !removed.contains("3.out,0.a"));
    assert!(removed.contains("1.out,2.b"));
    click(&mut editor, 496, 90);
    assert_eq!(graph(&mut editor), ready);
    click(&mut editor, 1080, 475);
    assert_eq!(editor.workspace.interactive.paint.pixels, expected);
    let saved = editor.capture_project().unwrap().to_text();
    assert!(saved.contains("3.out,0.a"));
    let pin = |app: &App| {
        let db = &app.workspace.context.doc.db;
        let source = db.get_by_uri("textures://hero/painted_albedo.png").unwrap();
        db.source_revision(source.id).unwrap()
    };
    let before = pin(&editor);
    click(&mut editor, 300, 222); // solid #1
    click(&mut editor, 1190, 370); // increase luma
    assert!(graph(&mut editor).contains("value=0.55"));
    assert_ne!(editor.workspace.interactive.paint.pixels, expected);
    assert_eq!(pin(&editor).version, before.version + 1);
    editor.handle_event(E::Undo).unwrap();
    assert_eq!(editor.workspace.interactive.paint.pixels, expected);
    // Undo republishes the old pixels at a new revision. Verify the full
    // session, including that new source manifest and the envelope checksum.
    let after = pin(&editor);
    assert_eq!(after.version, before.version + 2);
    assert_eq!(after.payload_sha256, before.payload_sha256);
    assert_ne!(after.manifest_sha256, before.manifest_sha256);
    let body = saved
        .split_once("session_sha256=")
        .unwrap()
        .0
        .replace(
            &format!("version={}\n", before.version),
            &format!("version={}\n", after.version),
        )
        .replace(&before.manifest_sha256, &after.manifest_sha256);
    let digest = asset_db::sha256_hex(body.as_bytes());
    assert_eq!(
        editor.capture_project().unwrap().to_text(),
        format!("{body}session_sha256={digest}\n")
    );
    editor.save_session_to_path(&scene).unwrap();
    drop(editor);
    let mut again = App::new_cpu_preview();
    again.load_session_from_path(&scene).unwrap();
    assert_eq!(again.workspace.interactive.paint.pixels, expected);
    assert!(graph(&mut again).contains("3.out,0.a"));
}

#[test]
fn a_bad_group_cannot_consume_history_or_change_the_draft() {
    let scene = project();
    let mut app = App::new_cpu_preview();
    app.save_session_to_path(&scene).unwrap();
    app.load_session_from_path(&scene).unwrap();
    draft(&mut app);
    let empty = graph(&mut app);
    click(&mut app, 190, 150); // Solid
    let before = graph(&mut app);
    click(&mut app, 198, 222);
    click(&mut app, 990, 612); // Save slot 1
    let good = fs::read_to_string(scene.with_file_name("material-01.bsgraph")).unwrap();
    let alt = scene.with_file_name("material-02.bsgraph");
    click(&mut app, 1190, 565);
    for bad in [
        good.replace("width=64", "width=65"),
        good.replace("image.solid", "image.missing"),
        good.replace("value=0.5", "value=1.5"),
        good.replace("0.out,out", "8.out,out"),
        format!("{good}{}", "x".repeat(16384)),
    ] {
        fs::write(&alt, bad).unwrap();
        click(&mut app, 1150, 612);
        assert!(
            app.mode_status.starts_with("Cannot edit"),
            "{}",
            app.mode_status
        );
        assert_eq!(graph(&mut app), before);
    }
    click(&mut app, 496, 90);
    assert_eq!(graph(&mut app), empty);
    click(&mut app, 720, 88); // discard
    let original = graph(&mut app);
    click(&mut app, 398, 90); // copy live
    click(&mut app, 430, 150);
    assert!(graph(&mut app).contains("image.invert"));
    click(&mut app, 720, 88);
    assert_eq!(graph(&mut app), original);
}

#[test]
fn tab_switches_shortcuts_and_cross_page_wires_leave_paint_alone() {
    let mut app = App::new_cpu_preview();
    let pixels = app.workspace.interactive.paint.pixels.clone();
    draft(&mut app);
    click(&mut app, 80, 150); // gradient
    for _ in 0..15 {
        click(&mut app, 195, 150);
    }
    click(&mut app, 430, 150); // invert #16 and auto-page
    click(&mut app, 720, 150); // previous
    click(&mut app, 184, 262); // gradient out
    click(&mut app, 835, 150); // next, source stays selected
    click(&mut app, 80, 248);
    let ready = graph(&mut app);
    assert!(ready.contains("0.out,16.a"), "{ready}");
    click(&mut app, 1168, 88); // back to Paint
    for (x, y) in [(270, 260), (60, 300), (138, 302), (180, 302)] {
        click(&mut app, x, y);
        assert!(app.mode_status.contains("draft"), "{}", app.mode_status);
        assert_eq!(graph(&mut app), ready);
    }
    app.handle_event(E::FunctionKey(1)).unwrap();
    app.handle_event(E::FunctionKey(2)).unwrap();
    click(&mut app, 80, 283);
    app.handle_event(E::QuickLoadSession).unwrap();
    assert!(app.mode_status.contains("draft"), "{}", app.mode_status);
    assert_eq!(graph(&mut app), ready);
    app.handle_event(E::Undo).unwrap();
    let empty = graph(&mut app);
    assert!(empty.contains("16,image.invert") && !empty.contains("0.out,16.a"));
    app.handle_event(E::Redo).unwrap();
    assert_eq!(graph(&mut app), ready);
    assert_eq!(app.workspace.interactive.paint.pixels, pixels);
    assert_eq!(app.workspace.interactive.paint.stroke_count, 0);
}
