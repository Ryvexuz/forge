use desktop_studio::studio_shell::{StudioMode, StudioTheme, StudioWorkspace};

#[test]
fn mode_switch_model_paint_engine_edit_is_zero_copy_and_preserves_context() {
    let mut ws = StudioWorkspace::new(StudioMode::Model);
    ws.focus_asset("textures/hero_albedo.png", [4.0, 2.0, 6.0]);
    ws.set_theme(StudioTheme::DaylightCad);
    ws.rebind_key("Space", "play_in_editor");

    for next in [
        StudioMode::Paint,
        StudioMode::Engine,
        StudioMode::Edit,
        StudioMode::Model,
    ] {
        ws.switch_mode(next);
    }

    assert_eq!(ws.active_mode, StudioMode::Model);
    assert_eq!(ws.context.core_copies, 0);
    assert_eq!(
        ws.context.selected_uri.as_deref(),
        Some("textures/hero_albedo.png")
    );
    assert_eq!(ws.context.camera_pos, [4.0, 2.0, 6.0]);
    assert_eq!(ws.theme, StudioTheme::DaylightCad);
    assert_eq!(ws.keymap.bindings["Space"], "play_in_editor");
    assert_eq!(ws.switch_history.len(), 5);

    // Lazy lifecycle: only the active mode panel stays mounted at any moment.
    assert_eq!(ws.mounted_modes(), vec![StudioMode::Model]);
    assert_eq!(ws.panels[&StudioMode::Paint].activations, 1);
    assert_eq!(ws.panels[&StudioMode::Paint].deactivations, 1);
}

#[test]
fn agent_integration_builds_level_inside_workspace() {
    let ws = StudioWorkspace::new(StudioMode::Engine);
    let level = ws
        .build_level_with_agent("steel arena with 3 platforms")
        .expect("agent builds level");
    assert_eq!(level.entities.len(), 6);
}
