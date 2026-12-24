//! Model, CAD, board and simulation inspector drawing.

use super::*;

/// Live reports keep the job name and any publication notices in the detailed
/// status. Fit the qualified summary ahead of those variable-length fields.
fn live_summary<'a>(status: &'a str, prefix: &str) -> Option<&'a str> {
    let (_, result) = status.rsplit_once(prefix)?;
    let (_, report) = result.split_once(": ")?;
    let (summary, _) = report.split_once(" — ")?;
    Some(summary)
}

pub(super) fn render_dcc_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    for (rect, label, _) in MODEL_CONTROLS {
        draw_button(fb, rect, label, accent, true);
    }
    let ik_on = view.interactive.dcc.foot_ik_enabled();
    draw_button(fb, DCC_STAGE_SCRUB_BTN, "SCRUB +", accent, true);
    draw_button(
        fb,
        DCC_STAGE_IK_BTN,
        if ik_on { "IK: ON" } else { "IK: OFF" },
        rgb(112, 212, 162),
        ik_on,
    );
    draw_button(fb, DCC_STAGE_USD_BTN, "USD INSP", rgb(118, 204, 244), true);
    draw_button(
        fb,
        DCC_STAGE_LOOKDEV_BTN,
        "LOOKDEV",
        rgb(232, 186, 86),
        true,
    );
    fb.draw_text(
        32,
        300,
        1,
        &truncate(&view.interactive.dcc.status_line(), 44),
        rgb(175, 190, 211),
    );
    fb.draw_text(32, 314, 1, &truncate(view.mode_status, 44), accent);
    fb.draw_text(
        32,
        328,
        1,
        "Quick files in scratch / building*.model",
        rgb(140, 156, 182),
    );
}

pub(super) fn render_cad_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let cad = &view.interactive.cad;
    fb.draw_text(
        32,
        151,
        1,
        &format!("SOLID: {}", truncate(cad.solid_name(), 22)),
        rgb(236, 242, 252),
    );
    draw_button(fb, CAD_CYCLE_BTN, "CYCLE", accent, true);

    fb.draw_text(
        32,
        179,
        1,
        &format!("FILLET: {:.1}mm", cad.fillet_r_m * 1000.0),
        rgb(208, 220, 240),
    );
    draw_button(fb, CAD_FILLET_DEC_BTN, "-", accent, false);
    draw_button(fb, CAD_FILLET_INC_BTN, "+", accent, false);

    draw_button(fb, CAD_EXPORT_STEP_BTN, "STEP", accent, true);
    draw_button(fb, CAD_EXPORT_STL_BTN, "STL", accent, true);
    draw_button(fb, CAD_EXPORT_GCODE_BTN, "GCODE", accent, true);
    draw_button(
        fb,
        CAD_IMPORT_VIS_BTN,
        "IMPORT CAD -> VISBUFFER",
        accent,
        true,
    );
    draw_button(fb, CAD_STUDY_BTN, "STUDY", accent, true);
    draw_button(
        fb,
        CAD_RETURN_TERRAIN_BTN,
        if view.is_imported_mesh {
            "RETURN TO TERRAIN [ACTIVE]"
        } else {
            "SCENE: TERRAIN"
        },
        rgb(120, 198, 152),
        view.is_imported_mesh,
    );

    fb.draw_text(
        32,
        298,
        1,
        &format!(
            "STP:{}({}F) STL:{} NC:{} T:{}",
            cad.last_step_bytes,
            cad.last_step_face_count,
            cad.last_stl_bytes,
            cad.last_gcode_bytes,
            cad.last_tri_count
        ),
        rgb(174, 192, 220),
    );
    fb.draw_text(
        32,
        314,
        1,
        &truncate(
            live_summary(view.mode_status, "approximate FEM ").unwrap_or(view.mode_status),
            44,
        ),
        rgb(142, 222, 168),
    );
}

pub(super) fn render_eda_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let eda = &view.interactive.eda;
    if crate::eda_project::validate(eda).is_err() {
        fb.draw_text(32, 148, 1, "Invalid continuity board", accent);
        return;
    }
    for (rect, label, _) in EDA_CONTROLS {
        draw_button(fb, rect, label, accent, false);
    }
    fb.draw_text(32, 382, 1, "REPLACE DIRECT ROUTE", accent);
    fb.draw_text(32, 470, 1, "Editor grid   +Y down", accent);
    fb.draw_text(32, 490, 1, "VCC row 2    GND row 7", accent);
    fb.draw_text(32, 510, 1, "Review only / fabrication pending", accent);
    draw_button(
        fb,
        EDA_LAYER_BTN,
        if eda.active_layer == 0 {
            "LYR:TOP"
        } else {
            "LYR:BOT"
        },
        accent,
        eda.active_layer == 0,
    );
    draw_button(fb, EDA_DRC_BTN, "DRC", accent, false);
    draw_button(fb, EDA_CLEAR_BTN, "CLR", accent, false);
    draw_button(fb, EDA_GERBER_BTN, "BUNDLE", accent, true);

    fb.fill_rect(
        EDA_GRID_RECT.x,
        EDA_GRID_RECT.y,
        EDA_GRID_RECT.w,
        EDA_GRID_RECT.h,
        rgb(16, 26, 22),
    );
    let cell_w = EDA_GRID_RECT.w / eda.width.max(1) as i32;
    let cell_h = EDA_GRID_RECT.h / eda.height.max(1) as i32;

    for gy in 0..eda.height {
        for gx in 0..eda.width {
            let idx = gy * eda.width + gx;
            let cx = EDA_GRID_RECT.x + gx as i32 * cell_w;
            let cy = EDA_GRID_RECT.y + gy as i32 * cell_h;
            let has_top = eda.top_copper[idx];
            let has_bot = eda.bottom_copper[idx];
            let pad = eda.pads.iter().find(|p| p.x == gx && p.y == gy);
            let fill = if pad.is_some() {
                rgb(245, 206, 92)
            } else if has_top && has_bot {
                rgb(198, 128, 224)
            } else if has_top {
                rgb(236, 108, 72)
            } else if has_bot {
                rgb(72, 188, 236)
            } else if gx == 0 || gy == 0 || gx + 1 == eda.width || gy + 1 == eda.height {
                rgb(28, 32, 42)
            } else {
                rgb(22, 34, 28)
            };
            fb.fill_rect(cx + 1, cy + 1, cell_w - 2, cell_h - 2, fill);
        }
    }
    fb.stroke_rounded_rect(
        EDA_GRID_RECT.x,
        EDA_GRID_RECT.y,
        EDA_GRID_RECT.w,
        EDA_GRID_RECT.h,
        2,
        rgb(64, 96, 80),
    );

    let drc_col = if eda.drc_violations == 0 {
        rgb(104, 224, 148)
    } else {
        rgb(248, 104, 98)
    };
    fb.draw_text(32, 308, 1, &eda.drc_summary, drc_col);
    let line = if let Some(summary) = live_summary(view.mode_status, "Live EDA thermal ") {
        truncate(summary, 44)
    } else {
        format!(
            "GBR+DRL: {} B | {}",
            eda.last_gerber_bytes,
            truncate(view.mode_status, 22)
        )
    };
    fb.draw_text(32, 324, 1, &line, rgb(186, 212, 232));
}

pub(super) fn render_sim_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    if view.interactive.motor.visible() {
        return crate::motor_panel::controls(fb, &view.interactive.motor, view.mode_status, accent);
    }
    let sim = &view.interactive.sim;
    fb.draw_text(
        32,
        149,
        1,
        &truncate(sim.preset_name(), 22),
        rgb(236, 242, 252),
    );
    draw_button(fb, SIM_PRESET_BTN, "CYCLE", accent, true);
    draw_button(fb, crate::motor_panel::TOGGLE, "MOTOR", accent, false);
    draw_button(fb, crate::sim_notebook::REOPEN, "NOTEBOOK", accent, false);

    fb.draw_text(
        32,
        176,
        1,
        &format!("LOAD: {:.0} kN", sim.load_kn),
        rgb(208, 220, 240),
    );
    if sim.preset_idx == 1 {
        let label = if sim.supported_strip {
            "L/4 STRIP"
        } else {
            "LINE"
        };
        draw_button(fb, SIM_FOOTPRINT_BTN, label, accent, sim.supported_strip);
    }
    draw_button(fb, SIM_LOAD_DEC_BTN, "-", accent, false);
    draw_button(fb, SIM_LOAD_INC_BTN, "+", accent, false);

    fb.draw_text(
        32,
        202,
        1,
        &format!("E: {:.0} GPa", sim.stiffness_gpa),
        rgb(208, 220, 240),
    );
    draw_button(fb, SIM_STIFF_DEC_BTN, "-", accent, false);
    draw_button(fb, SIM_STIFF_INC_BTN, "+", accent, false);

    draw_button(
        fb,
        SIM_SOLVE_BTN,
        &format!("{} + DB", sim.solver_label),
        accent,
        true,
    );

    draw_button(fb, SIM_CHECK_MESH_BTN, "CHECK MESH", accent, false);

    // Beam deflection curve canvas
    fb.fill_rounded_rect(32, 252, 278, 52, 4, rgb(18, 22, 30));
    fb.stroke_rounded_rect(32, 252, 278, 52, 4, rgb(48, 60, 80));
    let source = if sim.relative_stress.is_some() {
        "BASE Y / REL STRESS | SF UNVERIFIED"
    } else {
        "1D BEAM PREVIEW | SF UNVERIFIED"
    };
    fb.draw_text(40, 254, 1, source, rgb(174, 196, 224));
    fb.fill_rect(40, 265, 262, 1, rgb(64, 76, 98));
    for (i, &u) in sim.profile_y.iter().enumerate() {
        let px = 42 + (i as i32 * 256) / 15;
        let disp = (u.clamp(0.0, 1.0) * 34.0).round() as i32;
        let py = 265 + disp;
        let col = sim
            .relative_stress
            .as_ref()
            .map_or(rgb(132, 164, 208), |v| crate::viewport::stress_color(v[i]));
        fb.fill_rect(px - 2, 265, 6, disp.max(3), col);
        fb.fill_rect(px - 3, py - 2, 8, 5, col);
    }

    let sf = sim
        .safety_factor
        .map_or_else(|| "N/A".into(), |v| format!("{v:.2}"));
    let hz = sim
        .natural_freq_hz
        .map_or_else(|| "N/A".into(), |v| format!("{v:.2}Hz"));
    fb.draw_text(
        32,
        312,
        1,
        &format!(
            "Y:{:.2}mm S:{:.1}MPa SF:{sf} Beam:{hz}",
            sim.max_deflection_mm, sim.max_stress_mpa
        ),
        rgb(168, 226, 198),
    );
    fb.draw_text(
        32,
        326,
        1,
        &truncate(
            live_summary(view.mode_status, "Live Sim ").unwrap_or(view.mode_status),
            44,
        ),
        rgb(174, 196, 224),
    );
    draw_button(
        fb,
        crate::sim_suite_panel::TOGGLE_BTN,
        "RUN SUITE",
        accent,
        false,
    );
}
