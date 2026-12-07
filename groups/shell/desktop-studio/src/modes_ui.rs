//! Interactive Studio mode UI panels, hit-testing, and workspace/scratch resolvers
//! for `Cad`, `Geo`, `ImageTexture`, `DevSelfHost`, and `Audio`.

use std::path::{Path, PathBuf};

use studio_shell::{StudioId, StudioInteractiveState};

use crate::viewport::{StudioFramebuffer, rgb};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl UiRect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ModeUiAction {
    // CAD
    CadCycleSolid,
    CadAdjustFillet(f32),
    CadExportStep,
    CadImportVisBuffer,
    ReturnToTerrain,
    // Geo
    GeoCyclePreset,
    GeoAdjustElevation(f32),
    GeoApplyDemToTerrain,
    // Image
    ImagePaintStart { u: f32, v: f32 },
    ImagePaintDrag { u: f32, v: f32 },
    ImageCycleColor,
    ImageUndo,
    ImageRedo,
    ImageCommitAssetDb,
    // Dev
    DevScanWorkspace,
    DevPrevCrate,
    DevNextCrate,
    DevPrevFile,
    DevNextFile,
    DevRunCheck,
    // Audio
    AudioTogglePlay,
    AudioAdjustBpm(f32),
    AudioToggleStep { track: usize, step: usize },
    AudioPublishWav,
}

pub struct ModePanelView<'a> {
    pub active_studio: StudioId,
    pub interactive: &'a StudioInteractiveState,
    pub is_imported_mesh: bool,
    pub sculpt_stamp_count: usize,
    pub mode_status: &'a str,
}

// Shared layout rectangles inside the Left Inspector (`x = 24..318, y = 122..346`).
pub const MODE_PANEL_RECT: UiRect = UiRect::new(24, 136, 294, 208);

// CAD rects
pub const CAD_CYCLE_BTN: UiRect = UiRect::new(232, 144, 78, 22);
pub const CAD_FILLET_DEC_BTN: UiRect = UiRect::new(232, 172, 36, 22);
pub const CAD_FILLET_INC_BTN: UiRect = UiRect::new(274, 172, 36, 22);
pub const CAD_EXPORT_STEP_BTN: UiRect = UiRect::new(32, 202, 278, 26);
pub const CAD_IMPORT_VIS_BTN: UiRect = UiRect::new(32, 234, 278, 26);
pub const CAD_RETURN_TERRAIN_BTN: UiRect = UiRect::new(32, 266, 278, 24);

// Geo rects
pub const GEO_CYCLE_BTN: UiRect = UiRect::new(232, 144, 78, 22);
pub const GEO_ELEV_DEC_BTN: UiRect = UiRect::new(232, 172, 36, 22);
pub const GEO_ELEV_INC_BTN: UiRect = UiRect::new(274, 172, 36, 22);
pub const GEO_APPLY_TERRAIN_BTN: UiRect = UiRect::new(32, 204, 278, 28);

// Image rects
pub const IMG_CANVAS_RECT: UiRect = UiRect::new(32, 144, 128, 128);
pub const IMG_COLOR_BTN: UiRect = UiRect::new(204, 144, 106, 22);
pub const IMG_UNDO_BTN: UiRect = UiRect::new(170, 174, 66, 24);
pub const IMG_REDO_BTN: UiRect = UiRect::new(244, 174, 66, 24);
pub const IMG_COMMIT_BTN: UiRect = UiRect::new(170, 206, 140, 26);

// Dev rects
pub const DEV_CRATE_PREV_BTN: UiRect = UiRect::new(204, 142, 26, 20);
pub const DEV_CRATE_NEXT_BTN: UiRect = UiRect::new(234, 142, 26, 20);
pub const DEV_SCAN_BTN: UiRect = UiRect::new(264, 142, 46, 20);
pub const DEV_FILE_PREV_BTN: UiRect = UiRect::new(254, 166, 26, 20);
pub const DEV_FILE_NEXT_BTN: UiRect = UiRect::new(284, 166, 26, 20);
pub const DEV_RUN_CHECK_BTN: UiRect = UiRect::new(32, 190, 94, 22);

// Audio rects
pub const AUDIO_PLAY_BTN: UiRect = UiRect::new(32, 142, 62, 20);
pub const AUDIO_BPM_DEC_BTN: UiRect = UiRect::new(154, 142, 24, 20);
pub const AUDIO_BPM_INC_BTN: UiRect = UiRect::new(182, 142, 24, 20);
pub const AUDIO_WAV_BTN: UiRect = UiRect::new(214, 142, 96, 20);
pub const AUDIO_GRID_X0: i32 = 46;
pub const AUDIO_GRID_Y0: i32 = 168;
pub const AUDIO_PAD_W: i32 = 13;
pub const AUDIO_PAD_H: i32 = 15;
pub const AUDIO_PAD_PITCH_X: i32 = 16;
pub const AUDIO_PAD_PITCH_Y: i32 = 18;

pub const fn has_interactive_panel(studio: StudioId) -> bool {
    matches!(
        studio,
        StudioId::Cad
            | StudioId::Geo
            | StudioId::ImageTexture
            | StudioId::DevSelfHost
            | StudioId::Audio
    )
}

pub fn hit_test_mode_ui(
    studio: StudioId,
    x: i32,
    y: i32,
    is_drag: bool,
) -> Option<ModeUiAction> {
    match studio {
        StudioId::Cad if !is_drag => {
            if CAD_CYCLE_BTN.contains(x, y) {
                Some(ModeUiAction::CadCycleSolid)
            } else if CAD_FILLET_DEC_BTN.contains(x, y) {
                Some(ModeUiAction::CadAdjustFillet(-0.004))
            } else if CAD_FILLET_INC_BTN.contains(x, y) {
                Some(ModeUiAction::CadAdjustFillet(0.004))
            } else if CAD_EXPORT_STEP_BTN.contains(x, y) {
                Some(ModeUiAction::CadExportStep)
            } else if CAD_IMPORT_VIS_BTN.contains(x, y) {
                Some(ModeUiAction::CadImportVisBuffer)
            } else if CAD_RETURN_TERRAIN_BTN.contains(x, y) {
                Some(ModeUiAction::ReturnToTerrain)
            } else {
                None
            }
        }
        StudioId::Geo if !is_drag => {
            if GEO_CYCLE_BTN.contains(x, y) {
                Some(ModeUiAction::GeoCyclePreset)
            } else if GEO_ELEV_DEC_BTN.contains(x, y) {
                Some(ModeUiAction::GeoAdjustElevation(-2.0))
            } else if GEO_ELEV_INC_BTN.contains(x, y) {
                Some(ModeUiAction::GeoAdjustElevation(2.0))
            } else if GEO_APPLY_TERRAIN_BTN.contains(x, y) {
                Some(ModeUiAction::GeoApplyDemToTerrain)
            } else {
                None
            }
        }
        StudioId::ImageTexture => {
            if IMG_CANVAS_RECT.contains(x, y) {
                let u = ((x - IMG_CANVAS_RECT.x) as f32 + 0.5) / IMG_CANVAS_RECT.w as f32;
                let v = ((y - IMG_CANVAS_RECT.y) as f32 + 0.5) / IMG_CANVAS_RECT.h as f32;
                if is_drag {
                    Some(ModeUiAction::ImagePaintDrag {
                        u: u.clamp(0.0, 1.0),
                        v: v.clamp(0.0, 1.0),
                    })
                } else {
                    Some(ModeUiAction::ImagePaintStart {
                        u: u.clamp(0.0, 1.0),
                        v: v.clamp(0.0, 1.0),
                    })
                }
            } else if is_drag {
                None
            } else if IMG_COLOR_BTN.contains(x, y) {
                Some(ModeUiAction::ImageCycleColor)
            } else if IMG_UNDO_BTN.contains(x, y) {
                Some(ModeUiAction::ImageUndo)
            } else if IMG_REDO_BTN.contains(x, y) {
                Some(ModeUiAction::ImageRedo)
            } else if IMG_COMMIT_BTN.contains(x, y) {
                Some(ModeUiAction::ImageCommitAssetDb)
            } else {
                None
            }
        }
        StudioId::DevSelfHost if !is_drag => {
            if DEV_CRATE_PREV_BTN.contains(x, y) {
                Some(ModeUiAction::DevPrevCrate)
            } else if DEV_CRATE_NEXT_BTN.contains(x, y) {
                Some(ModeUiAction::DevNextCrate)
            } else if DEV_SCAN_BTN.contains(x, y) {
                Some(ModeUiAction::DevScanWorkspace)
            } else if DEV_FILE_PREV_BTN.contains(x, y) {
                Some(ModeUiAction::DevPrevFile)
            } else if DEV_FILE_NEXT_BTN.contains(x, y) {
                Some(ModeUiAction::DevNextFile)
            } else if DEV_RUN_CHECK_BTN.contains(x, y) {
                Some(ModeUiAction::DevRunCheck)
            } else {
                None
            }
        }
        StudioId::Audio if !is_drag => {
            if AUDIO_PLAY_BTN.contains(x, y) {
                Some(ModeUiAction::AudioTogglePlay)
            } else if AUDIO_BPM_DEC_BTN.contains(x, y) {
                Some(ModeUiAction::AudioAdjustBpm(-5.0))
            } else if AUDIO_BPM_INC_BTN.contains(x, y) {
                Some(ModeUiAction::AudioAdjustBpm(5.0))
            } else if AUDIO_WAV_BTN.contains(x, y) {
                Some(ModeUiAction::AudioPublishWav)
            } else {
                for track in 0..4 {
                    for step in 0..16 {
                        let px = AUDIO_GRID_X0 + step as i32 * AUDIO_PAD_PITCH_X;
                        let py = AUDIO_GRID_Y0 + track as i32 * AUDIO_PAD_PITCH_Y;
                        let pad = UiRect::new(px, py, AUDIO_PAD_W, AUDIO_PAD_H);
                        if pad.contains(x, y) {
                            return Some(ModeUiAction::AudioToggleStep { track, step });
                        }
                    }
                }
                None
            }
        }
        _ => None,
    }
}

pub fn render_mode_panel(
    fb: &mut StudioFramebuffer,
    view: &ModePanelView<'_>,
    accent: u32,
) {
    let px = 12;
    let cy = 124;

    let title = match view.active_studio {
        StudioId::Cad => "CAD PARAMETRIC + STEP AP214",
        StudioId::Geo => "GEO DEM + BSLEVEL BRIDGE",
        StudioId::ImageTexture => "IMAGE 64x64 PAINT CANVAS",
        StudioId::DevSelfHost => "DEV SELF-HOST WORKSPACE",
        StudioId::Audio => "AUDIO 16x4 STEP SEQUENCER",
        _ => return,
    };
    fb.draw_text(px + 14, cy, 1, title, accent);
    fb.fill_rounded_rect(
        MODE_PANEL_RECT.x,
        MODE_PANEL_RECT.y,
        MODE_PANEL_RECT.w,
        MODE_PANEL_RECT.h,
        6,
        rgb(27, 33, 46),
    );
    fb.stroke_rounded_rect(
        MODE_PANEL_RECT.x,
        MODE_PANEL_RECT.y,
        MODE_PANEL_RECT.w,
        MODE_PANEL_RECT.h,
        6,
        rgb(48, 58, 78),
    );

    match view.active_studio {
        StudioId::Cad => render_cad_panel(fb, view, accent),
        StudioId::Geo => render_geo_panel(fb, view, accent),
        StudioId::ImageTexture => render_image_panel(fb, view, accent),
        StudioId::DevSelfHost => render_dev_panel(fb, view, accent),
        StudioId::Audio => render_audio_panel(fb, view, accent),
        _ => {}
    }
}

fn render_cad_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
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

    draw_button(fb, CAD_EXPORT_STEP_BTN, "EXPORT STEP AP214", accent, true);
    draw_button(
        fb,
        CAD_IMPORT_VIS_BTN,
        "IMPORT CAD -> VISBUFFER",
        accent,
        true,
    );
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
            "STEP: {} B | TRIS: {}",
            cad.last_step_bytes, cad.last_tri_count
        ),
        rgb(174, 192, 220),
    );
    fb.draw_text(
        32,
        314,
        1,
        &truncate(view.mode_status, 44),
        rgb(142, 222, 168),
    );
}

fn render_geo_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let geo = &view.interactive.geo;
    fb.draw_text(
        32,
        151,
        1,
        &format!("DEM: {}", truncate(geo.preset_name(), 22)),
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

    fb.draw_text(
        32,
        244,
        1,
        &format!("BIOME: {}", geo.biome().as_str().to_ascii_uppercase()),
        rgb(154, 228, 148),
    );
    fb.draw_text(
        32,
        262,
        1,
        &format!(
            "DEM GRID: {}x{} | SEED: {}",
            geo.last_dem_dims.0, geo.last_dem_dims.1, geo.seed
        ),
        rgb(186, 200, 222),
    );
    fb.draw_text(
        32,
        280,
        1,
        &format!("SCULPT STAMPS: {}", view.sculpt_stamp_count),
        rgb(186, 200, 222),
    );
    fb.draw_text(
        32,
        304,
        1,
        &truncate(view.mode_status, 44),
        rgb(142, 222, 168),
    );
}

fn render_image_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let paint = &view.interactive.paint;
    // Draw 64x64 texture at 2x2 scale inside IMG_CANVAS_RECT (128x128).
    let w = paint.width.min(64);
    let h = paint.height.min(64);
    for py in 0..h {
        for px in 0..w {
            let [r, g, b, _] = paint.pixels[py * paint.width + px];
            fb.fill_rect(
                IMG_CANVAS_RECT.x + (px as i32) * 2,
                IMG_CANVAS_RECT.y + (py as i32) * 2,
                2,
                2,
                rgb(r, g, b),
            );
        }
    }
    fb.stroke_rounded_rect(
        IMG_CANVAS_RECT.x - 1,
        IMG_CANVAS_RECT.y - 1,
        IMG_CANVAS_RECT.w + 2,
        IMG_CANVAS_RECT.h + 2,
        2,
        accent,
    );

    let [sr, sg, sb, _] = paint.brush_color;
    fb.fill_rounded_rect(170, 144, 28, 22, 4, rgb(sr, sg, sb));
    fb.stroke_rounded_rect(170, 144, 28, 22, 4, rgb(235, 240, 248));
    draw_button(fb, IMG_COLOR_BTN, "COLOR", accent, true);
    draw_button(fb, IMG_UNDO_BTN, "UNDO", accent, !paint.undo_stack.is_empty());
    draw_button(fb, IMG_REDO_BTN, "REDO", accent, !paint.redo_stack.is_empty());
    draw_button(fb, IMG_COMMIT_BTN, "COMMIT ASSETDB", accent, true);

    fb.draw_text(
        170,
        244,
        1,
        &format!("STROKES: {}", paint.stroke_count),
        rgb(220, 228, 244),
    );
    fb.draw_text(
        170,
        260,
        1,
        &format!(
            "U/R: {}/{}",
            paint.undo_stack.len(),
            paint.redo_stack.len()
        ),
        rgb(174, 186, 210),
    );
    fb.draw_text(
        32,
        286,
        1,
        "URI: textures://hero/painted_albedo.png",
        rgb(194, 206, 228),
    );
    fb.draw_text(
        32,
        304,
        1,
        "LMB DRAG IN CANVAS TO PAINT",
        rgb(154, 170, 198),
    );
    fb.draw_text(
        32,
        322,
        1,
        &truncate(view.mode_status, 44),
        rgb(142, 222, 168),
    );
}

fn render_dev_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let dev = &view.interactive.dev;
    let crate_name = dev
        .crates
        .get(dev.selected_crate_idx)
        .map(String::as_str)
        .unwrap_or("<not scanned>");
    fb.draw_text(
        32,
        148,
        1,
        &format!("CRATE: {}", truncate(crate_name, 20)),
        rgb(236, 242, 252),
    );
    draw_button(fb, DEV_CRATE_PREV_BTN, "<", accent, false);
    draw_button(fb, DEV_CRATE_NEXT_BTN, ">", accent, false);
    draw_button(fb, DEV_SCAN_BTN, "SCAN", accent, true);

    let file_name = dev
        .files
        .get(dev.selected_file_idx)
        .map(String::as_str)
        .unwrap_or("<none>");
    fb.draw_text(
        32,
        172,
        1,
        &format!("FILE: {}", truncate(file_name, 28)),
        rgb(200, 216, 238),
    );
    draw_button(fb, DEV_FILE_PREV_BTN, "<", accent, false);
    draw_button(fb, DEV_FILE_NEXT_BTN, ">", accent, false);

    draw_button(fb, DEV_RUN_CHECK_BTN, "RUN CHECK", accent, true);
    let check_lbl = match dev.last_exit_code {
        Some(0) => "CHECK: OK (exit 0)".to_string(),
        Some(c) => format!("CHECK: EXIT {c}"),
        None => "CHECK: IDLE".to_string(),
    };
    let check_col = match dev.last_exit_code {
        Some(0) => rgb(104, 224, 138),
        Some(_) => rgb(245, 112, 102),
        None => rgb(174, 186, 210),
    };
    fb.draw_text(134, 196, 1, &check_lbl, check_col);

    // Source line preview box
    fb.fill_rounded_rect(32, 218, 278, 118, 4, rgb(18, 22, 30));
    fb.stroke_rounded_rect(32, 218, 278, 118, 4, rgb(44, 54, 72));
    if dev.preview_lines.is_empty() {
        fb.draw_text(40, 228, 1, "Press [SCAN] to browse forge", rgb(156, 170, 194));
    } else {
        for (i, line) in dev.preview_lines.iter().take(10).enumerate() {
            let formatted = format!("{:>2}: {}", i + 1, line);
            fb.draw_text(
                38,
                224 + i as i32 * 11,
                1,
                &truncate(&formatted, 43),
                rgb(198, 222, 206),
            );
        }
    }
}

fn render_audio_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let audio = &view.interactive.audio;
    draw_button(
        fb,
        AUDIO_PLAY_BTN,
        if audio.playing { "STOP" } else { "PLAY" },
        accent,
        audio.playing,
    );
    fb.draw_text(
        100,
        148,
        1,
        &format!("BPM:{:.0}", audio.bpm),
        rgb(236, 242, 252),
    );
    draw_button(fb, AUDIO_BPM_DEC_BTN, "-", accent, false);
    draw_button(fb, AUDIO_BPM_INC_BTN, "+", accent, false);
    draw_button(fb, AUDIO_WAV_BTN, "WAV -> DB", accent, true);

    const TRACK_LABELS: [&str; 4] = ["K", "S", "B", "L"];
    for (track, &lbl) in TRACK_LABELS.iter().enumerate() {
        let py = AUDIO_GRID_Y0 + track as i32 * AUDIO_PAD_PITCH_Y;
        fb.draw_text(32, py + 4, 1, lbl, rgb(184, 198, 222));
        for step in 0..16 {
            let px = AUDIO_GRID_X0 + step as i32 * AUDIO_PAD_PITCH_X;
            let active = audio.steps[track][step];
            let is_playhead = audio.playhead_step == step;
            let fill = if active && is_playhead {
                rgb(245, 248, 255)
            } else if active {
                accent
            } else if is_playhead {
                rgb(64, 78, 102)
            } else if step % 4 == 0 {
                rgb(40, 48, 64)
            } else {
                rgb(30, 36, 48)
            };
            fb.fill_rect(px, py, AUDIO_PAD_W, AUDIO_PAD_H, fill);
            if is_playhead {
                fb.stroke_rounded_rect(px, py, AUDIO_PAD_W, AUDIO_PAD_H, 1, rgb(245, 248, 255));
            }
        }
    }

    // 8-band spectrum bars
    let spec_y_bottom = 304;
    let spec_max_h = 50;
    fb.fill_rounded_rect(32, 248, 278, 60, 4, rgb(18, 22, 30));
    for (b, &val) in audio.spectrum_bands.iter().enumerate() {
        let bar_h = ((val.clamp(0.0, 1.0) * spec_max_h as f32).round() as i32).max(2);
        let bx = 42 + b as i32 * 33;
        let by = spec_y_bottom - bar_h;
        let bar_col = if b < 2 {
            accent
        } else if b < 5 {
            rgb(96, 224, 168)
        } else {
            rgb(112, 198, 245)
        };
        fb.fill_rect(bx, by, 24, bar_h, bar_col);
    }

    fb.draw_text(
        32,
        318,
        1,
        &format!(
            "WAV: {} B | PK: {:.2} | STEP: {:02}",
            audio.last_wav_bytes, audio.last_peak, audio.playhead_step
        ),
        rgb(168, 218, 198),
    );
}

fn draw_button(
    fb: &mut StudioFramebuffer,
    rect: UiRect,
    label: &str,
    accent: u32,
    highlighted: bool,
) {
    let bg = if highlighted {
        rgb(42, 52, 72)
    } else {
        rgb(32, 39, 54)
    };
    let border = if highlighted {
        accent
    } else {
        rgb(64, 76, 98)
    };
    fb.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 4, bg);
    fb.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, 4, border);
    let text_w = label.len() as i32 * 6;
    let tx = rect.x + ((rect.w - text_w) / 2).max(4);
    let ty = rect.y + ((rect.h - 7) / 2).max(2);
    fb.draw_text(tx, ty, 1, label, rgb(240, 245, 255));
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

/// Resolves a scratch output path via `BROADSWORD_SCRATCH_DIR` -> ancestor `scratch/` -> `temp_dir()`.
pub fn resolve_scratch_file(filename: &str) -> PathBuf {
    if let Some(dir) = std::env::var_os("BROADSWORD_SCRATCH_DIR") {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return p.join(filename);
        }
    }
    if let Ok(mut cur) = std::env::current_dir() {
        for _ in 0..8 {
            let scratch = cur.join("scratch");
            if scratch.is_dir() {
                return scratch.join(filename);
            }
            if !cur.pop() {
                break;
            }
        }
    }
    std::env::temp_dir().join(filename)
}

/// Locates `(forge_root, repo_root)` by walking ancestors from CWD or the running executable.
pub fn resolve_forge_and_repo_roots() -> Option<(PathBuf, PathBuf)> {
    let mut seeds = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        seeds.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        seeds.push(dir.to_path_buf());
    }

    for seed in seeds {
        let mut cur: &Path = &seed;
        for _ in 0..10 {
            let proj_forge = cur.join("projects").join("forge");
            if proj_forge.join("Cargo.toml").is_file() && proj_forge.join("core").is_dir() {
                return Some((proj_forge, cur.to_path_buf()));
            }
            if cur.join("Cargo.toml").is_file()
                && cur.join("core").is_dir()
                && cur.join("groups").is_dir()
            {
                let repo_root = cur
                    .parent()
                    .and_then(|p| p.parent())
                    .filter(|p| p.join("projects").join("forge").join("Cargo.toml").is_file())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| cur.to_path_buf());
                return Some((cur.to_path_buf(), repo_root));
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
        }
    }
    None
}
