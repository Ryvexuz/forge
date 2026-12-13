use std::collections::BTreeMap;

use asset_db::AssetKind;
use live_link::{FemAnalysisPayload, MaterialSpec};
use desktop_studio::studio_shell::{
    ScriptError, StudioId, StudioMode, StudioTheme, StudioWorkspace, exec_script,
    execute_studio_preset,
};

#[test]
fn script_drives_full_ui_create_edit_query_parity() {
    let mut ws_ui = StudioWorkspace::new(StudioMode::Model);
    ws_ui.set_theme(StudioTheme::DaylightCad);
    ws_ui.rebind_key("Space", "toggle_sim");
    ws_ui.context.doc.db.upsert(
        "textures/albedo.png",
        AssetKind::Texture,
        b"rgba_v1".to_vec(),
        BTreeMap::new(),
    );
    ws_ui.context.doc.db.upsert(
        "textures/albedo.png",
        AssetKind::Texture,
        b"rgba_v2".to_vec(),
        BTreeMap::new(),
    );
    ws_ui.focus_asset("textures/albedo.png", [1.5, 2.5, 9.0]);
    ws_ui
        .context
        .doc
        .publish_cad_part("spar_01", [0.5, 0.2, 0.1], MaterialSpec::aluminum_6061(), 64, 120)
        .unwrap();
    ws_ui
        .context
        .doc
        .attach_fem_result(
            "spar_01",
            FemAnalysisPayload {
                max_von_mises_pa: 69.0e6,
                safety_factor: Some(4.0),
                max_displacement_m: 0.0002,
                natural_freq_hz: Some(210.0),
            },
        )
        .unwrap();
    for m in [StudioMode::Paint, StudioMode::Engine, StudioMode::Edit] {
        ws_ui.switch_mode(m);
    }

    let script = r#"
        # Replicate identical workspace creation, edits, and queries via script
        set_theme daylight
        rebind_key Space toggle_sim
        create_asset textures/albedo.png texture rgba_v1
        create_asset textures/albedo.png texture rgba_v2
        focus_asset textures/albedo.png 1.5 2.5 9.0
        publish_cad spar_01 0.5 0.2 0.1 aluminum
        attach_fem spar_01 69000000 4.0 0.0002 210.0
        switch_mode paint
        switch_mode engine
        switch_mode edit
        query mode
        query theme
        query key Space
        query selected
        query camera
        query asset_version textures/albedo.png
        query asset_count
        query part_mass spar_01
        query part_sf spar_01
        query core_copies
    "#;

    let mut ws_script = StudioWorkspace::new(StudioMode::Model);
    let out = exec_script(&mut ws_script, script).expect("script executes cleanly");
    assert_eq!(out.executed_commands, 20);
    assert_eq!(out.queries.len(), 10);

    // Exact workspace parity between direct UI calls and script calls
    assert_eq!(ws_script.active_mode, ws_ui.active_mode);
    assert_eq!(ws_script.theme, ws_ui.theme);
    assert_eq!(ws_script.keymap.bindings, ws_ui.keymap.bindings);
    assert_eq!(ws_script.context.selected_uri, ws_ui.context.selected_uri);
    assert_eq!(ws_script.context.camera_pos, ws_ui.context.camera_pos);
    assert_eq!(ws_script.switch_history, ws_ui.switch_history);
    assert_eq!(
        ws_script.context.doc.db.asset_count(),
        ws_ui.context.doc.db.asset_count()
    );
    assert_eq!(
        ws_script.context.doc.get_part("spar_01"),
        ws_ui.context.doc.get_part("spar_01")
    );

    let qmap: BTreeMap<_, _> = out.queries.into_iter().collect();
    assert_eq!(qmap["mode"], "edit");
    assert_eq!(qmap["theme"], "daylight");
    assert_eq!(qmap["key Space"], "toggle_sim");
    assert_eq!(qmap["selected"], "textures/albedo.png");
    assert_eq!(qmap["camera"], "1.500,2.500,9.000");
    assert_eq!(qmap["asset_version textures/albedo.png"], "2");
    assert_eq!(qmap["part_mass spar_01"], "27.000000");
    assert_eq!(qmap["part_sf spar_01"], "4.0000");
    assert_eq!(qmap["core_copies"], "0");
}

#[test]
fn script_drives_all_nine_studio_presets_and_agent_level_builder() {
    let mut ws_ui = StudioWorkspace::default();
    for id in [
        StudioId::Dcc,
        StudioId::ImageTexture,
        StudioId::Cad,
        StudioId::Media,
        StudioId::Audio,
        StudioId::SimAnalysis,
        StudioId::DevSelfHost,
        StudioId::Eda,
        StudioId::Geo,
    ] {
        execute_studio_preset(&mut ws_ui, id).unwrap();
    }

    let script = r#"
        run_studio dcc
        run_studio image
        run_studio cad
        run_studio media
        run_studio audio
        run_studio sim
        run_studio dev
        run_studio eda
        run_studio geo
        build_level aluminum obstacle course with 4 platforms
        query asset_version level://scripted/latest
        query asset_count
        query mode
    "#;
    let mut ws_script = StudioWorkspace::default();
    let out = exec_script(&mut ws_script, script).expect("studios & build_level script");
    assert_eq!(ws_script.active_mode, StudioMode::Geo);
    assert_eq!(
        ws_script.context.doc.db.asset_count(),
        ws_ui.context.doc.db.asset_count() + 1
    );
    let qmap: BTreeMap<_, _> = out.queries.into_iter().collect();
    assert_eq!(qmap["asset_version level://scripted/latest"], "1");
    assert_eq!(qmap["mode"], "geo");
}

#[test]
fn script_rejects_invalid_commands_arity_and_unknown_targets() {
    let mut ws = StudioWorkspace::default();
    for (bad, expect_line) in [
        ("unknown_cmd x", 1),
        ("switch_mode warp_drive", 1),
        ("focus_asset a b c", 1),
        ("query part_mass missing_part", 1),
        ("switch_mode paint\npublish_cad p 1.0 nan 1.0 steel", 2),
        ("set_audio_fx invalid_fx", 1),
    ] {
        let err = exec_script(&mut ws, bad).unwrap_err();
        match err {
            ScriptError::LineError { line, .. } => assert_eq!(line, expect_line),
        }
    }
}

#[test]
fn script_sets_and_queries_audio_fx_and_rejects_invalid() {
    use desktop_studio::studio_shell::AudioMasterFx;

    let mut ws = StudioWorkspace::default();
    let out = exec_script(
        &mut ws,
        "set_audio_fx warm\nquery audio_fx\nset_audio_fx lowpass\nquery audio_fx\n",
    )
    .expect("valid audio_fx script");
    assert_eq!(out.executed_commands, 4);
    assert_eq!(out.queries[0], ("audio_fx".into(), "warm".into()));
    assert_eq!(out.queries[1], ("audio_fx".into(), "lowpass".into()));
    assert_eq!(ws.interactive.audio.master_fx, AudioMasterFx::LowPass);
    assert!(exec_script(&mut ws, "set_audio_fx bogus").is_err());
    assert_eq!(ws.context.core_copies, 0);
}
