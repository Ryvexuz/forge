use desktop_studio::studio_shell::{StudioWorkspace, exec_script};

fn main() {
    let mut ws = StudioWorkspace::default();
    let script = "\
        set_theme high_contrast\n\
        create_asset tex/ui_icon.png texture icon_bytes\n\
        publish_cad frame_rail 1.0 0.2 0.05 aluminum\n\
        attach_fem frame_rail 55200000 5.0 0.0001 180.0\n\
        switch_mode paint\n\
        switch_mode engine\n\
        query mode\n\
        query part_mass frame_rail\n\
        query part_sf frame_rail\n\
        query core_copies\n";
    let out = exec_script(&mut ws, script).expect("script runs cleanly");
    println!(
        "script_parity_check: ok commands={} queries={} core_copies={}",
        out.executed_commands,
        out.queries.len(),
        ws.context.core_copies
    );
}
