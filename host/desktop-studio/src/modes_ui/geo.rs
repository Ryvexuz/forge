//! Terrain and level inspector drawing.

use super::*;

pub(super) fn render_geo_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let geo = &view.interactive.geo;
    let dem_label = if view.imported_geo_overlays.is_some() {
        geo.loaded_dem_name.as_str()
    } else {
        geo.preset_name()
    };
    fb.draw_text(
        32,
        151,
        1,
        &format!("DEM: {}", truncate(dem_label, 22)),
        rgb(236, 242, 252),
    );
    draw_button(fb, GEO_CYCLE_BTN, "PRESET", accent, true);

    fb.draw_text(
        32,
        179,
        1,
        &format!("ELEV SCALE: {:.1}m", geo.elevation_scale),
        rgb(208, 220, 240),
    );
    draw_button(fb, GEO_ELEV_DEC_BTN, "-", accent, false);
    draw_button(fb, GEO_ELEV_INC_BTN, "+", accent, false);

    draw_button(
        fb,
        GEO_APPLY_TERRAIN_BTN,
        "APPLY DEM -> TERRAIN + BSLEVEL",
        accent,
        true,
    );
    let export_label = if view.imported_geo_overlays.is_some() {
        "EXPORT PRINT MAP (.SVG + .PNG)"
    } else {
        "EXPORT CONTOUR MAP (.SVG)"
    };
    draw_button(
        fb,
        GEO_EXPORT_SVG_BTN,
        export_label,
        rgb(112, 212, 162),
        true,
    );
    draw_button(
        fb,
        GEO_BIOME_BTN,
        &format!("BIOME: {} [M]", view.active_biome_label),
        rgb(232, 186, 86),
        true,
    );
    draw_button(
        fb,
        GEO_PKG_GAME_BTN,
        "PKG GAME [F8]",
        rgb(96, 224, 152),
        true,
    );

    let grid_line = match view.imported_geo_overlays {
        Some(overlays) => format!(
            "GRID: {}x{} | OVL: {} | SVG: {}B",
            geo.last_dem_dims.0, geo.last_dem_dims.1, overlays, geo.last_svg_bytes
        ),
        None => format!(
            "GRID: {}x{} | SVG: {} B",
            geo.last_dem_dims.0, geo.last_dem_dims.1, geo.last_svg_bytes
        ),
    };
    fb.draw_text(32, 284, 1, &grid_line, rgb(186, 200, 222));
    fb.draw_text(
        32,
        300,
        1,
        &format!(
            "SCULPT STAMPS: {} | SEED: {}",
            view.sculpt_stamp_count, geo.seed
        ),
        rgb(186, 200, 222),
    );
    fb.draw_text(
        32,
        318,
        1,
        &truncate(view.mode_status, 44),
        rgb(142, 222, 168),
    );
    draw_button(
        fb,
        GEO_IMPORT_REAL_BTN,
        "REAL GEOTIFF",
        rgb(118, 204, 244),
        true,
    );
}
