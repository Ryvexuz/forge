use std::path::PathBuf;

use asset_db::AssetKind;
use brep_kernel::step::import_step_solid;
use desktop_studio::cad_workspace::{CadBackend, CadWorkspace};
use desktop_studio::capability_pipeline::default_brep_config;
use desktop_studio::studio_shell::{
    StudioAction, StudioId, StudioWorkspace, all_studio_presets, apply_studio_action,
    execute_studio_preset,
};
use live_link::LevelBiome;

/// Slices a STEP AP214 document from `ADVANCED_BREP_SHAPE_REPRESENTATION` onward so
/// single-truth geometry comparisons ignore OCCT's per-write header timestamp and monotonic
/// `STEPControl_Writer` product counter.
fn step_brep_body(step_text: &str) -> &str {
    step_text
        .find("ADVANCED_BREP_SHAPE_REPRESENTATION")
        .map(|pos| &step_text[pos..])
        .unwrap_or(step_text)
}

#[test]
fn all_nine_studio_presets_defined_and_executable() {
    let presets = all_studio_presets();
    assert_eq!(presets.len(), 9);

    let mut ws = StudioWorkspace::default();
    let expected_nodes = [
        "4.3", "4.4", "4.5", "4.6", "4.7", "4.8", "4.9", "4.10", "4.11",
    ];

    for (preset, &node) in presets.iter().zip(expected_nodes.iter()) {
        assert_eq!(preset.roadmap_node, node);
        assert!(!preset.panels.is_empty());
        let outcome = execute_studio_preset(&mut ws, preset.id).expect("preset succeeds");
        assert_eq!(outcome.node, node);
        assert!(outcome.asset_version >= 1);
        assert_ne!(outcome.content_hash, 0);
    }

    assert_eq!(ws.context.core_copies, 0);
    assert!(ws.context.doc.db.asset_count() >= 9);
}

#[test]
fn cad_and_geo_presets_populate_live_link_bodies() {
    let mut ws = StudioWorkspace::default();
    execute_studio_preset(&mut ws, StudioId::Cad).unwrap();
    let cad_body = ws.context.doc.spawn_game_body("motor_mount_v1").unwrap();
    assert!(cad_body.mass_kg > 0.0);

    execute_studio_preset(&mut ws, StudioId::Geo).unwrap();
    let terrain_body = ws.context.doc.spawn_game_body("geo_terrain_patch").unwrap();
    assert!(terrain_body.mass_kg > 0.0);
}

#[test]
fn cad_interactive_parametric_and_step_publish() {
    let mut ws = StudioWorkspace::default();
    ws.interactive.cad.cycle_solid();
    ws.interactive.cad.adjust_fillet(0.004);
    ws.interactive.cad.adjust_scale(0.25);

    let (uri, step_text) = ws
        .interactive
        .cad
        .export_step_and_publish(&mut ws.context.doc)
        .expect("export STEP and publish");
    assert_eq!(uri, "cad://exports/flanged_plate.step");
    assert!(step_text.contains("ISO-10303-21;"));
    assert!(step_text.contains("MANIFOLD_SOLID_BREP("));
    assert_eq!(ws.interactive.cad.last_step_bytes, step_text.len());
    assert!(ws.interactive.cad.last_step_face_count > 6);
    assert!(ws.interactive.cad.last_tri_count > 0);

    // Single-truth parity with CadWorkspace in active backend
    let direct_ws =
        CadWorkspace::from_cad_studio_state(&ws.interactive.cad).expect("CadWorkspace active");
    let direct_step = direct_ws
        .export_step_ap214()
        .expect("direct STEP AP214 export");
    assert_eq!(
        step_brep_body(&step_text),
        step_brep_body(&direct_step.step_text),
        "interactive export_step_and_publish must match CadWorkspace STEP B-rep geometry"
    );

    // Pure-Rust STEP roundtrip parity regardless of whether OCCT is staged
    let pure_ws =
        CadWorkspace::from_cad_studio_state_with_backend(&ws.interactive.cad, CadBackend::PureRust)
            .expect("CadWorkspace PureRust");
    let pure_step = pure_ws.export_step_ap214().expect("PureRust STEP export");
    let brep_cfg = default_brep_config().expect("brep config");
    let reimported =
        import_step_solid(&pure_step.step_text, &brep_cfg).expect("brep-kernel STEP roundtrip");
    assert!(
        reimported.solid.faces().len() > 6,
        "pure-Rust filleted flanged_plate STEP must have >6 faces"
    );

    let body = ws.context.doc.spawn_game_body("flanged_plate").unwrap();
    assert!(body.mass_kg > 0.0);
    assert!(ws.context.doc.db.get_by_uri(&uri).is_some());
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn geo_interactive_dem_builds_playable_level_and_biomes() {
    let mut ws = StudioWorkspace::default();
    ws.interactive.geo.cycle_preset(); // volcanic_caldera -> Volcanic
    ws.interactive.geo.adjust_elevation(6.0);

    let level = ws
        .interactive
        .geo
        .build_playable_level(&mut ws.context.doc)
        .expect("build playable level");
    assert_eq!(level.name, "volcanic_caldera");
    assert_eq!(level.biome, LevelBiome::Volcanic);
    assert_eq!(ws.interactive.geo.last_dem_dims, (33, 33));

    let hf = level.heightfield.as_ref().expect("heightfield");
    assert_eq!((hf.ncols, hf.nrows), (33, 33));
    assert!(
        ws.context
            .doc
            .db
            .get_by_uri("geo://levels/volcanic_caldera.bslevel")
            .is_some()
    );
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn texture_paint_canvas_undo_redo_and_subscriber_invalidation() {
    let mut ws = StudioWorkspace::default();
    let sub = ws
        .context
        .doc
        .subscribe("viewport_texture_cache", Some(AssetKind::Texture));

    let before = ws.interactive.paint.pixels.clone();
    ws.interactive.paint.begin_stroke();
    ws.interactive.paint.paint_dab(0.5, 0.5);
    assert_ne!(ws.interactive.paint.pixels, before);
    assert_eq!(ws.interactive.paint.stroke_count, 1);

    let v1 = ws
        .interactive
        .paint
        .commit_to_asset_db(&mut ws.context.doc.db)
        .unwrap();
    assert_eq!(v1, 1);
    let ev1 = ws.context.doc.db.drain_events(sub);
    assert_eq!(ev1.len(), 1);
    assert_eq!(ev1[0].uri, "textures://hero/painted_albedo.png");

    assert!(ws.interactive.paint.undo());
    assert_eq!(ws.interactive.paint.pixels, before);
    assert!(ws.interactive.paint.redo());
    assert_ne!(ws.interactive.paint.pixels, before);

    ws.interactive.paint.cycle_color();
    ws.interactive.paint.begin_stroke();
    ws.interactive.paint.paint_dab(0.25, 0.75);
    let v2 = ws
        .interactive
        .paint
        .commit_to_asset_db(&mut ws.context.doc.db)
        .unwrap();
    assert_eq!(v2, 2);
    let ev2 = ws.context.doc.db.drain_events(sub);
    assert_eq!(ev2.len(), 1);
    assert_eq!(ev2[0].version, 2);
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn dev_workspace_scans_forge_previews_files_and_validates_errors() {
    let mut ws = StudioWorkspace::default();

    // Missing forge_root fails cleanly
    let missing_err = ws
        .interactive
        .dev
        .scan_workspace(&PathBuf::from("nonexistent_forge_root_dir"))
        .unwrap_err();
    assert!(!missing_err.is_empty());

    // Error handling on run_check_selected when no crate is selected or repo_root missing
    assert!(
        ws.interactive
            .dev
            .run_check_selected(&PathBuf::from("."))
            .is_err()
    );

    // Real forge workspace scan using CARGO_MANIFEST_DIR -> projects/forge
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let forge_root = manifest_dir
        .ancestors()
        .nth(2)
        .expect("projects/forge root")
        .to_path_buf();

    let count = ws
        .interactive
        .dev
        .scan_workspace(&forge_root)
        .expect("scan forge workspace");
    assert!(count >= 10, "expected >= 10 crates in forge, found {count}");
    assert!(
        ws.interactive
            .dev
            .crates
            .contains(&"core/live-link".to_string())
    );
    assert!(
        ws.interactive
            .dev
            .crates
            .contains(&"host/desktop-studio".to_string())
    );

    let live_idx = ws
        .interactive
        .dev
        .crates
        .iter()
        .position(|c| c == "core/live-link")
        .unwrap();
    ws.interactive.dev.select_crate(live_idx, &forge_root);
    assert!(!ws.interactive.dev.files.is_empty());
    let lib_idx = ws
        .interactive
        .dev
        .files
        .iter()
        .position(|f| f == "src/lib.rs")
        .expect("src/lib.rs in live-link");
    ws.interactive.dev.select_file(lib_idx, &forge_root);
    assert!(!ws.interactive.dev.preview_lines.is_empty());

    // Missing repo_root still fails cleanly without spawning nested cargo
    let bad_repo_err = ws
        .interactive
        .dev
        .run_check_selected(&PathBuf::from("missing_repo_root_dir"))
        .unwrap_err();
    assert!(!bad_repo_err.is_empty());
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn audio_pattern_sequencer_advances_and_synthesizes_valid_wav() {
    let mut ws = StudioWorkspace::default();
    let before_step = ws.interactive.audio.steps[0][1];
    ws.interactive.audio.toggle_step(0, 1);
    assert_ne!(ws.interactive.audio.steps[0][1], before_step);

    ws.interactive.audio.toggle_play();
    assert!(ws.interactive.audio.playing);
    ws.interactive.audio.advance(0.25);
    assert!(ws.interactive.audio.playhead_step > 0);
    assert!(ws.interactive.audio.spectrum_bands.iter().any(|&b| b > 0.0));

    let wav = ws
        .interactive
        .audio
        .synthesize_wav_and_publish(&mut ws.context.doc.db);
    assert!(wav.len() > 44);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(ws.interactive.audio.last_wav_bytes, wav.len());
    assert!(ws.interactive.audio.last_peak > 0.05);

    let rec = ws
        .context
        .doc
        .db
        .get_by_uri("audio://masters/track_01_master.wav")
        .expect("audio asset stored");
    assert_eq!(rec.payload.as_slice(), wav.as_slice());

    let step0_pcm = ws.interactive.audio.synthesize_step_pcm16(0, 22_050);
    assert!(!step0_pcm.is_empty());
    assert!(
        step0_pcm.iter().any(|&s| s != 0),
        "default step 0 (kick+bass) should synthesize non-zero PCM16"
    );
    ws.interactive.audio.steps[0][1] = false;
    ws.interactive.audio.steps[1][1] = false;
    ws.interactive.audio.steps[2][1] = false;
    ws.interactive.audio.steps[3][1] = false;
    let silent_pcm = ws.interactive.audio.synthesize_step_pcm16(1, 22_050);
    assert!(silent_pcm.iter().all(|&s| s == 0));

    let out = apply_studio_action(&mut ws, StudioAction::CadCycleSolid).unwrap();
    assert_eq!(out, "flanged_plate");
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn dev_workspace_edit_save_and_path_traversal_guard() {
    let mut ws = StudioWorkspace::default();
    let root = std::env::temp_dir().join(format!("bs-dev-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let crate_src = root.join("core").join("sample-crate").join("src");
    std::fs::create_dir_all(&crate_src).unwrap();
    std::fs::write(
        root.join("core").join("sample-crate").join("Cargo.toml"),
        "[package]\nname = \"sample-crate\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(crate_src.join("lib.rs"), "pub fn hello() -> i32 { 1 }\n").unwrap();

    assert_eq!(ws.interactive.dev.scan_workspace(&root).unwrap(), 1);
    ws.interactive.dev.toggle_editing();
    assert!(ws.interactive.dev.editing);
    ws.interactive.dev.insert_newline();
    for ch in "// self-edited".chars() {
        ws.interactive.dev.insert_char(ch);
    }
    assert!(ws.interactive.dev.dirty);
    let saved_path = ws
        .interactive
        .dev
        .save_current_file(&root)
        .expect("save inside temp forge root");
    assert!(!ws.interactive.dev.dirty);
    let disk = std::fs::read_to_string(&saved_path).unwrap();
    assert!(disk.contains("// self-edited"), "disk={disk}");

    // Path traversal attempt must fail closed.
    ws.interactive.dev.files[0] = "../../escape.rs".to_string();
    let err = ws
        .interactive
        .dev
        .save_current_file(&root)
        .expect_err("path traversal must fail");
    assert!(err.contains("traversal"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn media_studio_trim_split_and_edl_publish() {
    let mut ws = StudioWorkspace::default();
    let initial_clips = ws.interactive.media.clips.len();
    let dur_before = ws.interactive.media.clips[0].duration_sec;
    ws.interactive.media.trim_selected(1.0);
    assert!((ws.interactive.media.clips[0].duration_sec - (dur_before + 1.0)).abs() < 1e-4);
    ws.interactive.media.adjust_gain(-2.0);
    assert!(ws.interactive.media.split_selected_at_playhead());
    assert_eq!(ws.interactive.media.clips.len(), initial_clips + 1);

    let uri = apply_studio_action(&mut ws, StudioAction::MediaExportEdl).unwrap();
    assert_eq!(uri, "media://timelines/master.edl");
    let rec = ws
        .context
        .doc
        .db
        .get_by_uri(&uri)
        .expect("EDL published to AssetDb");
    let text = String::from_utf8_lossy(&rec.payload);
    assert!(text.contains("TITLE: BROADSWORD_MEDIA_TIMELINE"));
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn eda_studio_trace_drc_and_gerber_publish() {
    let mut ws = StudioWorkspace::default();
    assert_eq!(ws.interactive.eda.run_drc(), 0);
    // Toggle copper on board edge (x = 0) -> triggers DRC edge clearance violation.
    assert!(ws.interactive.eda.toggle_trace(0, 2));
    assert!(ws.interactive.eda.drc_violations > 0);
    // Undo that edge copper -> DRC returns clean.
    assert!(ws.interactive.eda.toggle_trace(0, 2));
    assert_eq!(ws.interactive.eda.drc_violations, 0);

    let uri = apply_studio_action(&mut ws, StudioAction::EdaExportGerber).unwrap();
    assert_eq!(uri, "eda://boards/main_top.gbr");
    let gbr = ws
        .context
        .doc
        .db
        .get_by_uri(&uri)
        .expect("Gerber in AssetDb");
    assert!(String::from_utf8_lossy(&gbr.payload).contains("%FSLAX34Y34*%"));
    assert!(
        ws.context
            .doc
            .db
            .get_by_uri("eda://boards/main.drl")
            .is_some()
    );
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn sim_studio_fem_solve_responds_to_load_and_stiffness() {
    let mut ws = StudioWorkspace::default();
    let d0 = ws.interactive.sim.max_deflection_mm;
    let s0 = ws.interactive.sim.max_stress_mpa;
    ws.interactive.sim.adjust_load(12.0);
    assert!(ws.interactive.sim.max_deflection_mm > d0 * 1.9);
    assert!(ws.interactive.sim.max_stress_mpa > s0 * 1.9);

    let d1 = ws.interactive.sim.max_deflection_mm;
    ws.interactive.sim.adjust_stiffness(100.0);
    assert!(ws.interactive.sim.max_deflection_mm < d1);

    let uri = apply_studio_action(&mut ws, StudioAction::SimRunSolve).unwrap();
    assert_eq!(uri, "sim://fem/beam_solution.json");
    assert!(ws.context.doc.db.get_by_uri(&uri).is_some());
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn geo_studio_exports_contour_svg_to_asset_db() {
    let mut ws = StudioWorkspace::default();
    let uri = apply_studio_action(&mut ws, StudioAction::GeoExportContourSvg).unwrap();
    assert_eq!(uri, "geo://maps/alpine_ridge.svg");
    let rec = ws
        .context
        .doc
        .db
        .get_by_uri(&uri)
        .expect("SVG map stored in AssetDb");
    let svg = String::from_utf8_lossy(&rec.payload);
    assert!(svg.contains("<svg "));
    assert!(svg.contains("<line "));
    assert!(ws.interactive.geo.last_svg_bytes > 500);
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn dev_workspace_paging_and_output_log_toggle() {
    let mut ws = StudioWorkspace::default();
    ws.interactive.dev.edit_lines = (1..=40).map(|i| format!("line {i}")).collect();
    ws.interactive.dev.move_cursor(0);
    assert_eq!(ws.interactive.dev.cursor_line, 0);
    ws.interactive.dev.page_cursor(2);
    assert_eq!(ws.interactive.dev.cursor_line, 20);
    ws.interactive.dev.page_cursor(-1);
    assert_eq!(ws.interactive.dev.cursor_line, 10);

    ws.interactive.dev.last_output_lines = (1..=25).map(|i| format!("log {i}")).collect();
    assert!(!ws.interactive.dev.show_output);
    ws.interactive.dev.toggle_output_view();
    assert!(ws.interactive.dev.show_output);
    ws.interactive.dev.page_cursor(1);
    assert_eq!(ws.interactive.dev.output_scroll, 10);
    assert_eq!(ws.interactive.dev.cursor_line, 10);
}

#[test]
fn texture_paint_eraser_radius_and_png_export() {
    let mut ws = StudioWorkspace::default();
    let paint = &mut ws.interactive.paint;
    let baseline = paint.pixels.clone();
    paint.adjust_radius(2.0);
    assert!((paint.brush_radius - 6.0).abs() < 1e-4);
    paint.begin_stroke();
    paint.paint_dab(0.5, 0.5);
    assert_ne!(paint.pixels, baseline);

    paint.toggle_eraser();
    assert!(paint.eraser);
    paint.begin_stroke();
    for _ in 0..8 {
        paint.paint_dab(0.5, 0.5);
    }

    let source_version = paint.commit_to_asset_db(&mut ws.context.doc.db).unwrap();
    let png = paint
        .export_png_and_publish(&mut ws.context.doc.db)
        .expect("PNG export");
    assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    assert!(paint.last_png_bytes > 100);
    let source = ws
        .context
        .doc
        .db
        .get_by_uri("textures://hero/painted_albedo.png")
        .expect("editable source preserved");
    assert_eq!(source.version, source_version);
    assert_eq!(source.payload.as_slice(), paint.pixels.as_flattened());
    assert_eq!(
        source.metadata.get("format").map(String::as_str),
        Some("rgba8")
    );
    let rec = ws
        .context
        .doc
        .db
        .get_by_uri("exports://hero/painted_albedo.png")
        .expect("PNG published");
    assert_ne!(rec.id, source.id);
    assert_eq!(rec.payload.as_slice(), png);
    assert_eq!(rec.metadata.get("format").map(String::as_str), Some("png"));
    assert_eq!(ws.context.core_copies, 0);
}

fn load_editor_source(name: &str, text: &str) -> desktop_studio::studio_shell::DevWorkspaceState {
    let root = foundation::native::resolve_scratch_dir(None)
        .join(format!("studio-shell-{name}-{}", std::process::id()));
    let dir = root.join("core/sample");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"sample\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/lib.rs"), text).unwrap();
    let mut dev = desktop_studio::studio_shell::DevWorkspaceState::default();
    assert_eq!(dev.scan_workspace(&root).unwrap(), 1);
    let source = dev
        .files
        .iter()
        .position(|path| path.ends_with("lib.rs"))
        .unwrap();
    dev.select_file(source, &root);
    assert!(dev.can_edit());
    dev
}

#[test]
fn dev_workspace_2d_cursor_midline_edit_and_search() {
    let mut dev = load_editor_source(
        "cursor",
        "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { 2 }\npub fn gamma() -> i32 { 3 }",
    );
    dev.toggle_editing();
    dev.cursor_end();
    dev.move_col(-2); // right after '1' in "{ 1 }"
    dev.backspace();
    dev.insert_char('9');
    assert_eq!(dev.edit_lines[0], "pub fn alpha() -> i32 { 9 }");

    dev.cursor_home();
    dev.move_col(4);
    dev.insert_newline();
    assert_eq!(dev.edit_lines.len(), 4);
    assert_eq!(dev.edit_lines[0], "pub ");
    assert_eq!(dev.edit_lines[1], "fn alpha() -> i32 { 9 }");
    dev.backspace();
    assert_eq!(dev.edit_lines.len(), 3);
    assert_eq!(dev.edit_lines[0], "pub fn alpha() -> i32 { 9 }");

    let hit = dev.find_next("gamma");
    assert_eq!(hit, Some(2));
    assert_eq!(dev.cursor_line, 2);
}

#[test]
fn dev_workspace_undo_redo_and_rustc_error_jump() {
    use desktop_studio::studio_shell::interactive::DevWorkspaceState;

    let mut dev = load_editor_source("history", "fn ok() {}");
    dev.toggle_editing();
    dev.cursor_end();
    dev.insert_char('!');
    dev.insert_char('?');
    assert_eq!(dev.edit_lines[0], "fn ok() {}!?");
    assert!(dev.undo_edit());
    assert_eq!(dev.edit_lines[0], "fn ok() {}!");
    assert!(dev.undo_edit());
    assert_eq!(dev.edit_lines[0], "fn ok() {}");
    assert!(dev.redo_edit());
    assert_eq!(dev.edit_lines[0], "fn ok() {}!");

    let parsed_win = DevWorkspaceState::parse_rustc_error_location(&[
        "error[E0425]: cannot find value".to_string(),
        r"   --> C:\Users\demo\projects\forge\core\live-link\src\lib.rs:5:3".to_string(),
    ]);
    assert_eq!(
        parsed_win,
        Some((
            "C:/Users/demo/projects/forge/core/live-link/src/lib.rs".to_string(),
            5,
            3
        ))
    );

    let forge_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    dev.scan_workspace(&forge_root).expect("scan forge");
    dev.last_output_lines = vec!["  --> core/live-link/src/lib.rs:5:3".to_string()];
    let (jumped_file, line, col) = dev
        .jump_to_first_error(&forge_root)
        .expect("jump to diagnostic");
    assert_eq!(jumped_file, "core/live-link/src/lib.rs");
    assert_eq!((line, col), (5, 3));
    assert_eq!(dev.cursor_line, 4);
    assert_eq!(dev.cursor_col, 2);
}

#[test]
fn audio_mixer_mute_gain_and_cad_gcode_publish() {
    let mut ws = StudioWorkspace::default();
    for t in 0..4 {
        ws.interactive.audio.toggle_track_mute(t);
    }
    let _ = ws.interactive.audio.synthesize_wav();
    assert_eq!(ws.interactive.audio.last_peak, 0.0);

    ws.interactive.audio.toggle_track_mute(0);
    ws.interactive.audio.adjust_track_gain(0, 0.4);
    let _ = ws.interactive.audio.synthesize_wav();
    assert!(ws.interactive.audio.last_peak > 0.2);

    let (uri, gcode) = ws
        .interactive
        .cad
        .export_gcode_and_publish(&mut ws.context.doc)
        .expect("CAD G-code publish");
    assert_eq!(uri, "cad://cam/filleted_bracket.nc");
    assert!(gcode.contains("G21"));
    assert!(gcode.contains("M30"));
    assert!(ws.interactive.cad.last_gcode_bytes > 100);
    assert!(ws.context.doc.db.get_by_uri(&uri).is_some());
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn audio_stereo_wav_publish_channel_separation_and_gain_controls() {
    let mut ws = StudioWorkspace::default();
    let audio = &mut ws.interactive.audio;
    assert_eq!(audio.selected_track, 0);
    assert!(audio.stereo_export);
    audio.select_next_track();
    assert_eq!(audio.selected_track, 1);

    let wav = audio.synthesize_stereo_wav_and_publish(&mut ws.context.doc.db);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 2);
    let data_bytes = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
    assert!(data_bytes > 0);
    assert_eq!(wav.len(), 44 + data_bytes);

    let rec = ws
        .context
        .doc
        .db
        .get_by_uri("audio://studio/pattern_stereo.wav")
        .expect("stereo WAV published to AssetDb");
    assert_eq!(
        rec.metadata.get("format").map(String::as_str),
        Some("wav_pcm16_stereo")
    );

    // Measure L vs R energy difference (snare & lead are stereo-panned).
    let mut diff_energy = 0_u64;
    for &[l0, l1, r0, r1] in wav[44..].as_chunks::<4>().0 {
        let l = i16::from_le_bytes([l0, l1]) as i64;
        let r = i16::from_le_bytes([r0, r1]) as i64;
        diff_energy += l.abs_diff(r);
    }
    assert!(diff_energy > 10_000, "expected stereo L/R separation");

    // Verify gain/mute response in stereo synthesis.
    let peak_default = audio.last_peak;
    for t in 0..4 {
        audio.adjust_track_gain(t, -0.7);
    }
    let _ = audio.synthesize_stereo_wav();
    assert!(audio.last_peak < peak_default * 0.6);

    for t in 0..4 {
        audio.toggle_track_mute(t);
    }
    let _ = audio.synthesize_stereo_wav();
    assert_eq!(audio.last_peak, 0.0);
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn wave_g_pressure_painting_and_stereo_step_pcm16() {
    use desktop_studio::studio_shell::TexturePaintCanvas;

    let mut light = TexturePaintCanvas::default();
    let baseline = light.pixels.clone();
    light.begin_stroke();
    light.paint_dab_with_pressure(0.5, 0.5, 0.15);

    let mut heavy = TexturePaintCanvas::default();
    heavy.begin_stroke();
    heavy.paint_dab_with_pressure(0.5, 0.5, 1.0);

    let changed_light = light
        .pixels
        .iter()
        .zip(baseline.iter())
        .filter(|(a, b)| a != b)
        .count();
    let changed_heavy = heavy
        .pixels
        .iter()
        .zip(baseline.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(changed_light > 0 && changed_heavy > changed_light);

    let mut ws = StudioWorkspace::default();
    // Step 4 has Snare (panned left), so L/R step samples must differ cleanly.
    let pcm_lr = ws.interactive.audio.synthesize_step_stereo_pcm16(4, 22_050);
    assert!(pcm_lr.len() >= 512 && pcm_lr.len().is_multiple_of(2));
    let step_diff: u64 = pcm_lr
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[l, r]| (l as i64).abs_diff(r as i64))
        .sum();
    assert!(
        step_diff > 1_000,
        "expected stereo separation on step 4 snare"
    );

    for t in 0..4 {
        ws.interactive.audio.toggle_track_mute(t);
    }
    let silent = ws.interactive.audio.synthesize_step_stereo_pcm16(4, 22_050);
    assert!(silent.iter().all(|&s| s == 0));
}

#[test]
fn wave_i_audio_master_fx_and_dev_symbol_jump() {
    use desktop_studio::studio_shell::AudioMasterFx;

    let mut ws = StudioWorkspace::default();
    assert_eq!(ws.interactive.audio.master_fx, AudioMasterFx::Clean);
    let clean = ws.interactive.audio.synthesize_step_stereo_pcm16(4, 22_050);

    assert_eq!(
        ws.interactive.audio.cycle_master_fx(),
        AudioMasterFx::WarmDrive
    );
    let warm = ws.interactive.audio.synthesize_step_stereo_pcm16(4, 22_050);
    assert_ne!(warm, clean);

    assert_eq!(
        ws.interactive.audio.cycle_master_fx(),
        AudioMasterFx::LowPass
    );
    let lpf = ws.interactive.audio.synthesize_step_stereo_pcm16(4, 22_050);
    assert_ne!(lpf, clean);
    assert_ne!(lpf, warm);

    let hf_energy = |pcm: &[i16]| -> u64 {
        pcm.windows(4)
            .step_by(2)
            .map(|w| (w[0] as i64).abs_diff(w[2] as i64))
            .sum()
    };
    assert!(
        hf_energy(&lpf) < hf_energy(&clean),
        "LowPass FX must attenuate sample-to-sample high-frequency delta"
    );
    assert_eq!(ws.interactive.audio.cycle_master_fx(), AudioMasterFx::Clean);
    assert!(AudioMasterFx::parse("reverb_fake").is_err());

    ws.interactive.dev.edit_lines = vec![
        "// header".to_string(),
        "pub struct Widget { id: u32 }".to_string(),
        "impl Widget {".to_string(),
        "    pub fn compute(&self) -> u32 { self.id }".to_string(),
        "}".to_string(),
    ];
    ws.interactive.dev.cursor_line = 0;
    assert_eq!(
        ws.interactive.dev.jump_next_symbol(),
        Some((1, "Widget".to_string()))
    );
    assert_eq!(
        ws.interactive.dev.jump_next_symbol(),
        Some((2, "Widget".to_string()))
    );
    assert_eq!(
        ws.interactive.dev.jump_next_symbol(),
        Some((3, "compute".to_string()))
    );
    assert_eq!(
        ws.interactive.dev.jump_next_symbol(),
        Some((1, "Widget".to_string()))
    );
    assert_eq!(ws.context.core_copies, 0);
}

#[test]
fn honest_ui_indicators_use_real_step_counts_and_transparent_solver_labels() {
    let mut ws = StudioWorkspace::default();
    let (step_uri, step_txt) = ws
        .interactive
        .cad
        .export_step_and_publish(&mut ws.context.doc)
        .unwrap();
    let direct_ws =
        CadWorkspace::from_cad_studio_state(&ws.interactive.cad).expect("CadWorkspace active");
    let direct_step = direct_ws
        .export_step_ap214()
        .expect("direct STEP AP214 export");
    assert_eq!(
        step_brep_body(&step_txt),
        step_brep_body(&direct_step.step_text),
        "export_step_and_publish must match CadWorkspace STEP B-rep geometry"
    );
    let parsed = live_link::step_brep_summary(&step_txt);
    assert!(
        parsed.face_count > 6,
        "filleted_bracket STEP must report >6 real B-rep faces, got {}",
        parsed.face_count
    );
    assert_eq!(
        parsed.face_count, direct_step.counts.faces as usize,
        "STEP ADVANCED_FACE count must match CadWorkspace face count"
    );
    assert!(
        parsed.vertex_count > 8,
        "filleted_bracket STEP must report >8 real B-rep vertices, got {}",
        parsed.vertex_count
    );
    assert!(
        parsed.triangle_count >= parsed.face_count,
        "filleted_bracket STEP must report real triangulated face count"
    );
    assert_eq!(ws.interactive.cad.last_step_face_count, parsed.face_count);
    assert_eq!(ws.interactive.cad.last_vert_count, parsed.vertex_count);
    assert_eq!(ws.interactive.cad.last_tri_count, parsed.triangle_count);
    assert!(ws.context.doc.db.get_by_uri(&step_uri).is_some());

    assert!(ws.interactive.eda.drc_summary.contains("16x10 GRID DRC"));
    assert_eq!(ws.interactive.eda.drc_engine, "16x10_grid_clearance");

    assert!(ws.interactive.sim.solver_label.contains("1D"));
    let sim_out = execute_studio_preset(&mut ws, StudioId::SimAnalysis).unwrap();
    let sim_rec = ws.context.doc.db.get_by_uri(&sim_out.artifact_uri).unwrap();
    let sim_report = String::from_utf8_lossy(&sim_rec.payload);
    assert!(sim_report.contains("1d_euler_bernoulli_analytic"));
    assert!(!sim_report.contains("cfd=ok"));
    assert!(!sim_report.contains("multiphysics=ok"));

    let dev_out = execute_studio_preset(&mut ws, StudioId::DevSelfHost).unwrap();
    let dev_rec = ws.context.doc.db.get_by_uri(&dev_out.artifact_uri).unwrap();
    let dev_report = String::from_utf8_lossy(&dev_rec.payload);
    assert!(!dev_report.contains("check-deps=0_violations"));
}
