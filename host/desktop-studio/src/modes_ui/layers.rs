//! Paint, layered image previews and material cards.

use super::*;
use crate::live_adapters::pbr_layers::{infer_layer_channel, is_color_layer};
use crate::pbr_texture_bridge::PbrLayerChannel;
use crate::studio_shell::ImagePreviewChannel;

pub(super) fn image_panel_title(interactive: &StudioInteractiveState) -> &'static str {
    let Some(doc) = interactive.image_doc.as_ref() else {
        return if interactive.editable_image_doc().is_some() {
            "IMAGE 64x64 PAINT | PBR FROM LAYERS"
        } else {
            "IMAGE 64x64 PAINT CANVAS"
        };
    };
    match interactive.image_preview_channel {
        ImagePreviewChannel::Normal => "IMAGE | NORMAL ESTIMATE FROM LUMA",
        ImagePreviewChannel::Orm => "IMAGE | ORM ESTIMATE FROM LUMA",
        _ if (doc.width(), doc.height())
            == (IMG_CANVAS_RECT.w as u32, IMG_CANVAS_RECT.h as u32) =>
        {
            "IMAGE | 1:1 PREVIEW | PNG 64x64"
        }
        _ => "IMAGE | SCALED PREVIEW | PNG 64x64",
    }
}

pub(super) fn render_image_panel(
    fb: &mut StudioFramebuffer,
    view: &ModePanelView<'_>,
    accent: u32,
) {
    let paint = &view.interactive.paint;
    let doc_opt = view.interactive.image_doc.as_ref();
    if let Some(doc) = doc_opt {
        let active_layer = view.interactive.active_image_layer_index();
        let channel = view.interactive.image_preview_channel;
        if view
            .interactive
            .image_preview_cache
            .is_valid_for(doc, channel, active_layer)
        {
            render_image_doc_cached_preview(
                fb,
                IMG_CANVAS_RECT,
                &view.interactive.image_preview_cache,
                accent,
            );
        } else {
            let _ = render_image_doc_channel_preview(
                fb,
                IMG_CANVAS_RECT,
                doc,
                channel,
                active_layer,
                accent,
            );
        }
    } else {
        // Draw 64x64 texture at 2x2 scale inside IMG_CANVAS_RECT (128x128).
        let w = paint.width.min(64);
        let h = paint.height.min(64);
        fb.blit_rgba_2x(IMG_CANVAS_RECT.x, IMG_CANVAS_RECT.y, w, h, &paint.pixels);
        fb.stroke_rounded_rect(
            IMG_CANVAS_RECT.x - 1,
            IMG_CANVAS_RECT.y - 1,
            IMG_CANVAS_RECT.w + 2,
            IMG_CANVAS_RECT.h + 2,
            2,
            accent,
        );
    }

    let [sr, sg, sb, _] = paint.brush_color;
    let can_undo = doc_opt.map_or(!paint.undo_stack.is_empty(), |d| d.undo_len() > 0);
    let can_redo = doc_opt.map_or(!paint.redo_stack.is_empty(), |d| d.redo_len() > 0);
    let stroke_count = doc_opt.map_or(paint.stroke_count, |d| d.stroke_count());

    fb.fill_rounded_rect(170, 144, 28, 22, 4, rgb(sr, sg, sb));
    fb.stroke_rounded_rect(170, 144, 28, 22, 4, rgb(235, 240, 248));
    draw_button(fb, IMG_COLOR_BTN, "COLOR", accent, !paint.eraser);
    draw_button(fb, IMG_UNDO_BTN, "UND", accent, can_undo);
    draw_button(fb, IMG_REDO_BTN, "RED", accent, can_redo);
    draw_button(fb, IMG_ERASER_BTN, "ERS", rgb(245, 168, 86), paint.eraser);
    draw_button(fb, IMG_RAD_DEC_BTN, "-", accent, false);
    draw_button(fb, IMG_RAD_INC_BTN, "+", accent, false);
    fb.draw_text(
        244,
        204,
        1,
        &format!("R:{:.0}", paint.brush_radius),
        rgb(208, 222, 244),
    );
    draw_button(fb, IMG_LAYER_MODE_BTN, "LYR", accent, doc_opt.is_some());
    draw_button(fb, IMG_COMMIT_BTN, "DB", accent, false);
    draw_button(fb, IMG_EXPORT_PNG_BTN, "PNG", rgb(98, 218, 164), true);
    draw_button(fb, IMG_VIEW_HERO_BTN, "3D HERO", accent, true);
    draw_button(fb, IMG_PROC_GRAPH_BTN, "NODE+", rgb(118, 210, 245), true);

    if view.game_visible {
        draw_button(fb, crate::habit_editor::ENTRY, "LEVEL EDITOR", accent, true);
    } else {
        draw_button(
            fb,
            crate::material_panel::ENTRY,
            "MATERIAL GRAPH",
            accent,
            true,
        );
        fb.draw_text(
            145,
            278,
            1,
            &truncate(&format!("{stroke_count} STR"), 9),
            rgb(220, 228, 244),
        );
    }
    draw_button(
        fb,
        IMG_GAME_PREVIEW_BTN,
        "GAME VIEW",
        rgb(108, 224, 192),
        view.game_visible,
    );
    draw_button(
        fb,
        IMG_NODE_SOLID_BTN,
        &format!("SLD:{:.2}", view.proc_graph_solid),
        rgb(118, 210, 245),
        true,
    );
    draw_button(
        fb,
        IMG_NODE_UNDO_BTN,
        "N-UND",
        accent,
        view.proc_graph_undo_len > 0,
    );
    draw_button(
        fb,
        IMG_NODE_REDO_BTN,
        "N-RED",
        accent,
        view.proc_graph_redo_len > 0,
    );
    fb.draw_text(
        214,
        299,
        1,
        &format!("B:{:.2} E:{}", view.proc_graph_blend, view.proc_graph_evals),
        rgb(142, 214, 248),
    );
    fb.draw_text(
        32,
        315,
        1,
        &format!(
            "PNG {} B   GRAPH UNDO {}  REDO {}",
            paint.last_png_bytes, view.proc_graph_undo_len, view.proc_graph_redo_len
        ),
        rgb(154, 170, 198),
    );
    fb.draw_text(
        32,
        329,
        1,
        &truncate(view.mode_status, 44),
        rgb(142, 222, 168),
    );
}

/// Renders a composited multi-layer [`crate::studio_shell::ImageDocument`] preview
/// into `rect` on `fb`, downsampling cleanly when the document exceeds `rect`.
pub fn render_image_doc_preview(
    fb: &mut StudioFramebuffer,
    rect: UiRect,
    doc: &crate::studio_shell::ImageDocument,
    accent: u32,
) -> Result<(), crate::studio_shell::ImageDocError> {
    if rect.w <= 0 || rect.h <= 0 {
        return Ok(());
    }
    let pixels = doc.composite_rgba8_pixels()?;
    blit_rgba_scaled_preview(
        fb,
        rect,
        doc.width() as usize,
        doc.height() as usize,
        &pixels,
        accent,
    );
    Ok(())
}

/// Renders a specific [`crate::studio_shell::ImagePreviewChannel`] of `doc` into `rect` on `fb`.
pub fn render_image_doc_channel_preview(
    fb: &mut StudioFramebuffer,
    rect: UiRect,
    doc: &crate::studio_shell::ImageDocument,
    channel: crate::studio_shell::ImagePreviewChannel,
    active_layer: usize,
    accent: u32,
) -> Result<(), crate::studio_shell::ImageDocError> {
    if rect.w <= 0 || rect.h <= 0 {
        return Ok(());
    }
    let pixels = doc.preview_rgba8_pixels(channel, active_layer)?;
    blit_rgba_scaled_preview(
        fb,
        rect,
        doc.width() as usize,
        doc.height() as usize,
        &pixels,
        accent,
    );
    Ok(())
}

/// Blits an already-synced [`crate::studio_shell::ImagePreviewCache`] into `rect` on `fb`
/// with zero recompositing work on idle frames.
pub fn render_image_doc_cached_preview(
    fb: &mut StudioFramebuffer,
    rect: UiRect,
    cache: &crate::studio_shell::ImagePreviewCache,
    accent: u32,
) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    blit_rgba_scaled_preview(
        fb,
        rect,
        cache.width as usize,
        cache.height as usize,
        cache.pixels(),
        accent,
    );
}

fn blit_rgba_scaled_preview(
    fb: &mut StudioFramebuffer,
    rect: UiRect,
    src_w: usize,
    src_h: usize,
    pixels: &[[u8; 4]],
    accent: u32,
) {
    if rect.w <= 0 || rect.h <= 0 || src_w == 0 || src_h == 0 || pixels.len() < src_w * src_h {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    let dst_w = rect.w as usize;
    let dst_h = rect.h as usize;
    let fb_pixels = fb.pixels_mut();

    for dy in 0..dst_h {
        let py = rect.y + dy as i32;
        if py < 0 || py as usize >= fb_h {
            continue;
        }
        let sy = (dy * src_h) / dst_h;
        let src_row = sy * src_w;
        let dst_row = py as usize * fb_w;
        for dx in 0..dst_w {
            let px = rect.x + dx as i32;
            if px < 0 || px as usize >= fb_w {
                continue;
            }
            let sx = (dx * src_w) / dst_w;
            let [r, g, b, _] = pixels[src_row + sx];
            fb_pixels[dst_row + px as usize] = rgb(r, g, b);
        }
    }
    fb.stroke_rounded_rect(rect.x - 1, rect.y - 1, rect.w + 2, rect.h + 2, 2, accent);
}

/// Renders the Multi-Layer PBR Studio inspector card (layer stack, visibility, PBR channel,
/// dirty-tile cache telemetry, and Habit sync) in the left inspector when `image_doc` is active.
pub fn render_image_layer_pbr_card(
    fb: &mut StudioFramebuffer,
    interactive: &StudioInteractiveState,
    accent: u32,
) {
    let Some(doc) = interactive.image_doc.as_ref() else {
        return;
    };
    let active_idx = interactive.active_image_layer_index();
    let active_visible = doc.layer(active_idx).is_some_and(|l| l.visible);
    let channel = interactive.image_preview_channel;

    // A command's explicit overrides apply to that run only. The inspector
    // describes the default binding for the next run from the UI.
    fb.draw_text(
        26,
        426,
        1,
        "PBR DEFAULTS | NATIVE BAKE | SYNC 64x64",
        accent,
    );
    fb.fill_rounded_rect(24, 439, 294, 192, 6, rgb(26, 32, 44));
    fb.stroke_rounded_rect(24, 439, 294, 192, 6, rgb(48, 58, 78));

    draw_button(fb, IMG_LAYER_ADD_BTN, "+LYR", accent, true);
    draw_button(fb, IMG_LAYER_PREV_BTN, "<", accent, false);
    draw_button(fb, IMG_LAYER_NEXT_BTN, ">", accent, false);
    draw_button(
        fb,
        IMG_LAYER_VIS_BTN,
        if active_visible { "VIS" } else { "HID" },
        rgb(112, 212, 162),
        active_visible,
    );
    draw_button(
        fb,
        IMG_PBR_CHANNEL_BTN,
        &format!("CH:{}", channel.label()),
        rgb(245, 190, 92),
        channel != crate::studio_shell::ImagePreviewChannel::Composite,
    );
    draw_button(
        fb,
        IMG_SYNC_HABIT_BTN,
        "SYNC -> 64x64",
        rgb(118, 210, 245),
        false,
    );
    fb.draw_text(
        172,
        480,
        1,
        &format!(
            "{}x{} #{} ({}L)",
            doc.width(),
            doc.height(),
            active_idx,
            doc.layer_count()
        ),
        rgb(210, 224, 245),
    );

    // Layer stack list (top-most layer first, up to 6 visible rows)
    fb.fill_rounded_rect(32, 500, 278, 96, 4, rgb(18, 22, 30));
    fb.stroke_rounded_rect(32, 500, 278, 96, 4, rgb(42, 52, 70));
    let total = doc.layer_count();
    let max_rows = 6usize;
    let start_rev = if total > max_rows {
        let pos_from_top = total - 1 - active_idx;
        pos_from_top
            .saturating_sub(max_rows / 2)
            .min(total - max_rows)
    } else {
        0
    };
    for row in 0..max_rows.min(total) {
        let idx = total - 1 - (start_rev + row);
        let Some(layer) = doc.layer(idx) else {
            continue;
        };
        let ry = 505 + row as i32 * 15;
        let is_active = idx == active_idx;
        if is_active {
            fb.fill_rect(35, ry - 1, 272, 13, rgb(38, 48, 68));
        }
        let vis_tag = if layer.visible { "V" } else { "-" };
        let marker = if is_active { ">" } else { " " };
        let binding = infer_layer_channel(&layer.name);
        let origin = if binding == PbrLayerChannel::Material {
            "base"
        } else {
            "auto"
        };
        let space = if is_color_layer(binding) {
            "sRGB"
        } else {
            "LIN"
        };
        let mask = if layer.mask.is_some() { " MASK" } else { "" };
        let info = format!(
            "{:.0}%{mask} {origin} {} {space}",
            layer.opacity * 100.0,
            binding.as_str()
        );
        let prefix = format!("{marker}{vis_tag} #{idx}");
        let name: String = layer
            .name
            .chars()
            .take(15)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let line = (4..=14)
            .rev()
            .map(|n| format!("{prefix} {}  {info}", truncate(&name, n)))
            .find(|text| fb.measure_text_w(text, 1) <= 268)
            .unwrap_or_else(|| format!("{prefix} {info}"));
        let col = if !layer.visible {
            rgb(122, 132, 152)
        } else if is_active {
            rgb(245, 248, 255)
        } else {
            rgb(192, 206, 228)
        };
        fb.draw_text(38, ry + 2, 1, &line, col);
    }

    fb.draw_text(
        32,
        604,
        1,
        &format!(
            "CACHE UPD:{} DIRTY:{} STR:{}",
            interactive.image_preview_cache.update_count,
            interactive.image_preview_cache.last_dirty_tiles,
            doc.stroke_count()
        ),
        rgb(154, 196, 214),
    );
    fb.draw_text(
        32,
        618,
        1,
        &format!(
            "UNDO:{} REDO:{} CH:{}",
            doc.undo_len(),
            doc.redo_len(),
            channel.label()
        ),
        rgb(168, 222, 192),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_titles_distinguish_display_scale_estimates_and_retained_layers() {
        let mut state = StudioInteractiveState::default();
        assert_eq!(image_panel_title(&state), "IMAGE 64x64 PAINT CANVAS");
        state.ensure_image_doc(128, 128).unwrap();
        assert!(image_panel_title(&state).contains("1:1 PREVIEW"));
        state.image_doc = Some(crate::studio_shell::ImageDocument::new(20, 16).unwrap());
        assert!(image_panel_title(&state).contains("SCALED PREVIEW"));
        for channel in [ImagePreviewChannel::Orm, ImagePreviewChannel::Normal] {
            state.image_preview_channel = channel;
            let title = image_panel_title(&state);
            assert!(title.contains(channel.label()));
            assert!(title.contains("ESTIMATE FROM LUMA"));
        }
        state.hide_image_doc(false);
        assert!(image_panel_title(&state).contains("PBR FROM LAYERS"));
    }
}
