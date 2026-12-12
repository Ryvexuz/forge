use desktop_studio::studio_shell::{StudioMode, StudioWorkspace, all_studio_presets, execute_studio_preset};

fn main() {
    let mut ws = StudioWorkspace::new(StudioMode::Model);
    ws.focus_asset("hero/character", [1.0, 2.0, 5.0]);
    for mode in [StudioMode::Paint, StudioMode::Engine, StudioMode::Edit] {
        ws.switch_mode(mode);
    }
    let mut executed = 0;
    for preset in all_studio_presets() {
        execute_studio_preset(&mut ws, preset.id).expect("preset succeeds");
        executed += 1;
    }
    println!(
        "studio_shell_check: ok switches={} studios={} assets={} core_copies={}",
        ws.switch_history.len(),
        executed,
        ws.context.doc.db.asset_count(),
        ws.context.core_copies
    );
}
