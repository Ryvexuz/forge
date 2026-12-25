//! Software UI & lit 3D wireframe+shaded studio viewport renderer (`1280 x 720`)
//! with live `adaptive-geom` depth-buffered Cluster DAG + Voxel GI rasterization.

mod fem_view;
pub(crate) use fem_view::stress_color;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::shell_appearance::SharedAppearanceTheme;
use crate::studio_shell::{
    StudioId, StudioInteractiveState, StudioMode, StudioPreset, StudioTheme, WorkflowOutcome,
};
use adaptive_geom::{
    CameraView, ClusterDag, CutSelection, DagInstance, DagScene, InstancedCutSelection,
    VoxelBrickLod, VoxelGiGrid,
};
use editor_shell::theme::Theme as EditorTheme;
use editor_shell::viewport_state::{
    TransformGizmoMode, ViewportInspectorState, ViewportQualityMode,
};
use gpu::visbuffer::GpuDagCutStats;
use live_link::level::{LevelEntity, LevelEntityKind};

use crate::modes_ui::{
    ModePanelView, TimelineDriverSample, has_interactive_panel, render_mode_panel,
};
use crate::sculpt::SculptBrush;
use crate::ui_compositor::{StudioDockLayout, StudioUiCompositor};
use timeline::view::TimelineView;

pub const VIEWPORT_WIDTH: usize = 1280;
pub const VIEWPORT_HEIGHT: usize = 720;
pub const VIEWPORT_3D_W: u32 = 922;
pub const VIEWPORT_3D_H: u32 = 568;
/// Central 3D viewport client rectangle `(x0, y0, width, height)`.
pub const VIEWPORT_RECT: (i32, i32, i32, i32) =
    (344, 96, VIEWPORT_3D_W as i32, VIEWPORT_3D_H as i32);

#[must_use]
pub const fn point_in_viewport(x: i32, y: i32) -> bool {
    x >= VIEWPORT_RECT.0
        && x < VIEWPORT_RECT.0 + VIEWPORT_RECT.2
        && y >= VIEWPORT_RECT.1
        && y < VIEWPORT_RECT.1 + VIEWPORT_RECT.3
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdaptiveVizMode {
    LitGi,
    ClusterIds,
    VoxelFarField,
    GiRadiance,
}

impl AdaptiveVizMode {
    pub fn next(self) -> Self {
        match self {
            Self::LitGi => Self::ClusterIds,
            Self::ClusterIds => Self::VoxelFarField,
            Self::VoxelFarField => Self::GiRadiance,
            Self::GiRadiance => Self::LitGi,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LitGi => "LIT+GI",
            Self::ClusterIds => "CLUSTERS",
            Self::VoxelFarField => "VOXELS",
            Self::GiRadiance => "GI RAD",
        }
    }
}

pub const TOP_BAR_HEIGHT: i32 = 52;
const BRAND_LEFT: i32 = 12;
const BRAND_WIDTH: i32 = 152;
const TAB_AREA_LEFT: i32 = 176;
const TAB_WIDTH: i32 = 117;
const TAB_GAP: i32 = 4;
const TAB_TOP: i32 = 8;
const TAB_HEIGHT: i32 = 36;

pub const STUDIO_ORDER: [StudioId; 9] = [
    StudioId::Dcc,
    StudioId::ImageTexture,
    StudioId::Cad,
    StudioId::Media,
    StudioId::Audio,
    StudioId::SimAnalysis,
    StudioId::DevSelfHost,
    StudioId::Eda,
    StudioId::Geo,
];

#[inline]
pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    rgba(r, g, b, 255)
}

/// Converts an `editor_shell::theme::Theme` `#rrggbbaa` color into framebuffer `0xAARRGGBB`.
#[inline]
pub const fn rgba_hex_to_bgra(rgba_hex: u32) -> u32 {
    (rgba_hex >> 8) | 0xFF00_0000
}

fn shift_color(color: u32, delta: i16) -> u32 {
    let r = (((color >> 16) & 0xFF) as i16 + delta).clamp(0, 255) as u8;
    let g = (((color >> 8) & 0xFF) as i16 + delta).clamp(0, 255) as u8;
    let b = ((color & 0xFF) as i16 + delta).clamp(0, 255) as u8;
    rgb(r, g, b)
}

fn blend_color(a: u32, b: u32, t_num: u32, t_den: u32) -> u32 {
    let inv = t_den.saturating_sub(t_num);
    let r = ((((a >> 16) & 0xFF) * inv + ((b >> 16) & 0xFF) * t_num) / t_den) as u8;
    let g = ((((a >> 8) & 0xFF) * inv + ((b >> 8) & 0xFF) * t_num) / t_den) as u8;
    let bl = (((a & 0xFF) * inv + (b & 0xFF) * t_num) / t_den) as u8;
    rgb(r, g, bl)
}

/// Builds the canonical `editor_shell::theme::Theme` for a built-in [`StudioTheme`].
pub fn editor_theme_for_studio_theme(theme: StudioTheme) -> EditorTheme {
    match theme {
        StudioTheme::DarkForge => EditorTheme {
            bg: 0x0f1218ff,
            panel_bg: 0x161b25ff,
            header_bg: 0x161a24ff,
            border: 0x2c3446ff,
            text: 0xeef2faff,
            text_muted: 0x9eb0c8ff,
            ..EditorTheme::default()
        },
        StudioTheme::DaylightCad => EditorTheme {
            name: "daylight_cad".to_string(),
            bg: 0xe8edf5ff,
            panel_bg: 0xf4f7fbff,
            header_bg: 0xdce3eeff,
            header_active_bg: 0xffffffff,
            border: 0xb6c2d4ff,
            text: 0x18202cff,
            text_muted: 0x4f5f76ff,
            accent: 0x1f6febff,
            error_bg: 0xfadbd8ff,
            dormant_bg: 0xe2e7f0ff,
            ..EditorTheme::default()
        },
        StudioTheme::HighContrast => EditorTheme {
            name: "high_contrast".to_string(),
            bg: 0x000000ff,
            panel_bg: 0x08080cff,
            header_bg: 0x06060aff,
            header_active_bg: 0x181c26ff,
            border: 0xf0f4ffff,
            text: 0xffffffff,
            text_muted: 0xdce6ffff,
            accent: 0xffe600ff,
            error_bg: 0x990000ff,
            dormant_bg: 0x101014ff,
            ..EditorTheme::default()
        },
    }
}

/// Resolved BGRA (`0xAARRGGBB`) palette driving shell chrome and viewport framing.
///
/// [`ChromePalette::dark_forge`] preserves the exact historical default colors so the
/// default theme renders pixel-identically (preserving all existing frame hashes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChromePalette {
    pub is_default_dark: bool,
    pub accent_override: Option<u32>,
    pub darken_studio_accent: bool,
    pub boost_studio_accent: bool,
    pub canvas_bg: u32,
    pub bar_bg: u32,
    pub bar_border: u32,
    pub brand_bg: u32,
    pub brand_text: u32,
    pub tab_active_bg: u32,
    pub tab_inactive_bg: u32,
    pub tab_inactive_border: u32,
    pub tab_active_text: u32,
    pub tab_inactive_text: u32,
    pub panel_bg: u32,
    pub panel_border: u32,
    pub header_bg: u32,
    pub header_title_text: u32,
    pub header_sub_text: u32,
    pub card_bg: u32,
    pub card_alt_bg: u32,
    pub panel_item_bg: u32,
    pub card_border: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub text_subtle: u32,
    pub legend_text: u32,
    pub viewport_bg: u32,
    pub viewport_header_bg: u32,
    pub viewport_header_border: u32,
    pub grid_line: u32,
    pub adaptive_grid_line: u32,
    pub hud_bg: u32,
    pub hud_text: u32,
}

impl Default for ChromePalette {
    fn default() -> Self {
        Self::dark_forge()
    }
}

impl ChromePalette {
    pub const fn dark_forge() -> Self {
        Self {
            is_default_dark: true,
            accent_override: None,
            darken_studio_accent: false,
            boost_studio_accent: false,
            canvas_bg: rgb(15, 18, 24),
            bar_bg: rgb(22, 26, 36),
            bar_border: rgb(42, 50, 68),
            brand_bg: rgb(32, 38, 52),
            brand_text: rgb(238, 242, 250),
            tab_active_bg: rgb(38, 46, 64),
            tab_inactive_bg: rgb(26, 31, 42),
            tab_inactive_border: rgb(46, 54, 72),
            tab_active_text: rgb(248, 250, 255),
            tab_inactive_text: rgb(172, 182, 204),
            panel_bg: rgb(22, 27, 37),
            panel_border: rgb(44, 52, 70),
            header_bg: rgb(30, 36, 50),
            header_title_text: rgb(245, 248, 255),
            header_sub_text: rgb(164, 178, 204),
            card_bg: rgb(28, 33, 45),
            card_alt_bg: rgb(26, 32, 44),
            panel_item_bg: rgb(29, 35, 48),
            card_border: rgb(45, 54, 72),
            text_primary: rgb(220, 228, 242),
            text_secondary: rgb(196, 210, 232),
            text_muted: rgb(174, 186, 210),
            text_subtle: rgb(138, 152, 178),
            legend_text: rgb(192, 204, 224),
            viewport_bg: rgb(13, 16, 22),
            viewport_header_bg: rgb(20, 25, 34),
            viewport_header_border: rgb(36, 44, 60),
            grid_line: rgb(28, 35, 48),
            adaptive_grid_line: rgb(24, 30, 42),
            hud_bg: rgb(18, 22, 32),
            hud_text: rgb(228, 236, 248),
        }
    }

    pub const fn daylight_cad() -> Self {
        Self {
            is_default_dark: false,
            accent_override: None,
            darken_studio_accent: true,
            boost_studio_accent: false,
            canvas_bg: rgb(232, 237, 245),
            bar_bg: rgb(220, 227, 238),
            bar_border: rgb(176, 189, 208),
            brand_bg: rgb(255, 255, 255),
            brand_text: rgb(24, 32, 44),
            tab_active_bg: rgb(255, 255, 255),
            tab_inactive_bg: rgb(234, 239, 247),
            tab_inactive_border: rgb(186, 198, 216),
            tab_active_text: rgb(18, 24, 36),
            tab_inactive_text: rgb(68, 80, 100),
            panel_bg: rgb(244, 247, 251),
            panel_border: rgb(182, 194, 212),
            header_bg: rgb(230, 236, 245),
            header_title_text: rgb(18, 24, 36),
            header_sub_text: rgb(72, 86, 108),
            card_bg: rgb(236, 241, 248),
            card_alt_bg: rgb(232, 238, 246),
            panel_item_bg: rgb(234, 240, 248),
            card_border: rgb(184, 196, 214),
            text_primary: rgb(24, 32, 44),
            text_secondary: rgb(42, 54, 72),
            text_muted: rgb(79, 95, 118),
            text_subtle: rgb(96, 112, 134),
            legend_text: rgb(32, 42, 58),
            viewport_bg: rgb(238, 243, 250),
            viewport_header_bg: rgb(224, 231, 242),
            viewport_header_border: rgb(178, 191, 210),
            grid_line: rgb(196, 207, 224),
            adaptive_grid_line: rgb(190, 202, 220),
            hud_bg: rgb(246, 249, 253),
            hud_text: rgb(20, 28, 40),
        }
    }

    pub const fn high_contrast() -> Self {
        Self {
            is_default_dark: false,
            accent_override: None,
            darken_studio_accent: false,
            boost_studio_accent: true,
            canvas_bg: rgb(0, 0, 0),
            bar_bg: rgb(6, 6, 10),
            bar_border: rgb(240, 244, 255),
            brand_bg: rgb(0, 0, 0),
            brand_text: rgb(255, 255, 255),
            tab_active_bg: rgb(24, 28, 38),
            tab_inactive_bg: rgb(0, 0, 0),
            tab_inactive_border: rgb(208, 218, 236),
            tab_active_text: rgb(255, 255, 255),
            tab_inactive_text: rgb(232, 238, 255),
            panel_bg: rgb(8, 8, 12),
            panel_border: rgb(240, 244, 255),
            header_bg: rgb(14, 16, 22),
            header_title_text: rgb(255, 255, 255),
            header_sub_text: rgb(230, 238, 255),
            card_bg: rgb(10, 10, 14),
            card_alt_bg: rgb(10, 10, 14),
            panel_item_bg: rgb(14, 16, 22),
            card_border: rgb(224, 232, 248),
            text_primary: rgb(255, 255, 255),
            text_secondary: rgb(242, 246, 255),
            text_muted: rgb(220, 230, 255),
            text_subtle: rgb(206, 218, 245),
            legend_text: rgb(255, 255, 255),
            viewport_bg: rgb(0, 0, 0),
            viewport_header_bg: rgb(10, 12, 18),
            viewport_header_border: rgb(240, 244, 255),
            grid_line: rgb(84, 96, 120),
            adaptive_grid_line: rgb(84, 96, 120),
            hud_bg: rgb(0, 0, 0),
            hud_text: rgb(255, 255, 255),
        }
    }

    pub const fn for_studio_theme(theme: StudioTheme) -> Self {
        match theme {
            StudioTheme::DarkForge => Self::dark_forge(),
            StudioTheme::DaylightCad => Self::daylight_cad(),
            StudioTheme::HighContrast => Self::high_contrast(),
        }
    }

    pub fn from_editor_theme(theme: &EditorTheme) -> Self {
        if *theme == editor_theme_for_studio_theme(StudioTheme::DarkForge) {
            return Self::dark_forge();
        }
        if *theme == editor_theme_for_studio_theme(StudioTheme::DaylightCad) {
            return Self::daylight_cad();
        }
        if *theme == editor_theme_for_studio_theme(StudioTheme::HighContrast) {
            return Self::high_contrast();
        }
        let canvas_bg = rgba_hex_to_bgra(theme.bg);
        let panel_bg = rgba_hex_to_bgra(theme.panel_bg);
        let header_bg = rgba_hex_to_bgra(theme.header_bg);
        let header_active_bg = rgba_hex_to_bgra(theme.header_active_bg);
        let border = rgba_hex_to_bgra(theme.border);
        let text = rgba_hex_to_bgra(theme.text);
        let text_muted = rgba_hex_to_bgra(theme.text_muted);
        let accent = rgba_hex_to_bgra(theme.accent);
        let dormant_bg = rgba_hex_to_bgra(theme.dormant_bg);
        let card_bg = blend_color(panel_bg, header_bg, 1, 2);
        let is_light =
            (((canvas_bg >> 16) & 0xFF) + ((canvas_bg >> 8) & 0xFF) + (canvas_bg & 0xFF)) > 384;
        let viewport_bg = if is_light {
            shift_color(canvas_bg, 6)
        } else {
            shift_color(canvas_bg, -4)
        };
        let grid_line = blend_color(viewport_bg, border, 1, 2);
        Self {
            is_default_dark: false,
            accent_override: Some(accent),
            darken_studio_accent: false,
            boost_studio_accent: false,
            canvas_bg,
            bar_bg: header_bg,
            bar_border: border,
            brand_bg: header_active_bg,
            brand_text: text,
            tab_active_bg: header_active_bg,
            tab_inactive_bg: dormant_bg,
            tab_inactive_border: border,
            tab_active_text: text,
            tab_inactive_text: text_muted,
            panel_bg,
            panel_border: border,
            header_bg: header_active_bg,
            header_title_text: text,
            header_sub_text: text_muted,
            card_bg,
            card_alt_bg: panel_bg,
            panel_item_bg: card_bg,
            card_border: border,
            text_primary: text,
            text_secondary: blend_color(text, text_muted, 1, 3),
            text_muted,
            text_subtle: text_muted,
            legend_text: text,
            viewport_bg,
            viewport_header_bg: header_bg,
            viewport_header_border: border,
            grid_line,
            adaptive_grid_line: grid_line,
            hud_bg: header_bg,
            hud_text: text,
        }
    }

    #[inline]
    pub const fn text_or(&self, default_dark: u32, themed: u32) -> u32 {
        if self.is_default_dark {
            default_dark
        } else {
            themed
        }
    }

    pub fn resolve_accent(&self, studio: StudioId) -> u32 {
        if self.is_default_dark {
            return studio_accent_color(studio);
        }
        if let Some(accent) = self.accent_override {
            return accent;
        }
        let base = studio_accent_color(studio);
        if self.darken_studio_accent {
            scale_color(base, 0.78)
        } else if self.boost_studio_accent {
            blend_color(base, rgb(255, 255, 255), 1, 5)
        } else {
            base
        }
    }
}

pub fn studio_short_label(studio: StudioId) -> &'static str {
    match studio {
        StudioId::Dcc => "DCC",
        StudioId::ImageTexture => "IMAGE",
        StudioId::Cad => "CAD",
        StudioId::Media => "MEDIA",
        StudioId::Audio => "AUDIO",
        StudioId::SimAnalysis => "SIM",
        StudioId::DevSelfHost => "DEV",
        StudioId::Eda => "EDA",
        StudioId::Geo => "GEO",
    }
}

pub fn studio_accent_color(studio: StudioId) -> u32 {
    match studio {
        StudioId::Dcc => rgb(245, 130, 62),
        StudioId::ImageTexture => rgb(232, 92, 148),
        StudioId::Cad => rgb(72, 168, 245),
        StudioId::Media => rgb(172, 114, 245),
        StudioId::Audio => rgb(64, 206, 168),
        StudioId::SimAnalysis => rgb(242, 184, 58),
        StudioId::DevSelfHost => rgb(104, 214, 112),
        StudioId::Eda => rgb(56, 198, 214),
        StudioId::Geo => rgb(146, 204, 82),
    }
}

pub fn studio_index(studio: StudioId) -> usize {
    STUDIO_ORDER.iter().position(|&s| s == studio).unwrap_or(0)
}

pub fn studio_by_index(index: usize) -> Option<StudioId> {
    STUDIO_ORDER.get(index).copied()
}

/// Returns `(x, y, w, h)` for the `index`-th studio tab in the top tab bar (`0..9`).
pub fn tab_rect(index: usize) -> (i32, i32, i32, i32) {
    let x = TAB_AREA_LEFT + (index as i32) * (TAB_WIDTH + TAB_GAP);
    (x, TAB_TOP, TAB_WIDTH, TAB_HEIGHT)
}

/// Hit-tests client coordinates `(x, y)` against the 9 top-bar studio tabs.
pub fn hit_test_tab(x: i32, y: i32) -> Option<StudioId> {
    for (idx, &studio) in STUDIO_ORDER.iter().enumerate() {
        let (rx, ry, rw, rh) = tab_rect(idx);
        if x >= rx && x < rx + rw && y >= ry && y < ry + rh {
            return Some(studio);
        }
    }
    None
}

/// BGRA8 top-down framebuffer (`0xAARRGGBB`) backed by `editor-shell`, `vector2d`, and `text`.
pub struct StudioFramebuffer {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
    depth: Vec<f32>,
    ui: StudioUiCompositor,
    palette: ChromePalette,
    linked_theme: Option<Arc<Mutex<SharedAppearanceTheme>>>,
    linked_theme_revision: u64,
}

impl StudioFramebuffer {
    pub fn new(width: usize, height: usize) -> Self {
        let linked_theme = if width == VIEWPORT_WIDTH && height == VIEWPORT_HEIGHT {
            crate::shell_appearance::take_armed_theme_link()
        } else {
            None
        };
        let linked_theme_revision = linked_theme
            .as_ref()
            .map(|shared| shared.lock().unwrap_or_else(|e| e.into_inner()).revision)
            .unwrap_or(0);
        Self {
            width,
            height,
            pixels: vec![rgb(17, 20, 27); width * height],
            depth: vec![0.0; width * height],
            ui: StudioUiCompositor::new(width, height),
            palette: ChromePalette::dark_forge(),
            linked_theme,
            linked_theme_revision,
        }
    }

    pub(crate) fn sync_linked_theme(&mut self) {
        let Some(linked) = &self.linked_theme else {
            return;
        };
        let guard = linked.lock().unwrap_or_else(|e| e.into_inner());
        if guard.revision != self.linked_theme_revision {
            self.palette = guard.palette;
            self.ui.layout.theme = guard.editor_theme.clone();
            self.linked_theme_revision = guard.revision;
        }
    }

    fn acknowledge_linked_theme_revision(&mut self) {
        if let Some(linked) = &self.linked_theme {
            self.linked_theme_revision = linked.lock().unwrap_or_else(|e| e.into_inner()).revision;
        }
    }

    pub fn palette(&self) -> ChromePalette {
        if let Some(linked) = &self.linked_theme {
            let guard = linked.lock().unwrap_or_else(|e| e.into_inner());
            if guard.revision != self.linked_theme_revision {
                return guard.palette;
            }
        }
        self.palette
    }

    pub fn theme(&self) -> &EditorTheme {
        &self.ui.layout.theme
    }

    pub fn set_studio_theme(&mut self, theme: StudioTheme) {
        self.palette = ChromePalette::for_studio_theme(theme);
        self.ui.layout.theme = editor_theme_for_studio_theme(theme);
        self.acknowledge_linked_theme_revision();
    }

    pub fn set_editor_theme(&mut self, theme: EditorTheme) {
        self.palette = ChromePalette::from_editor_theme(&theme);
        self.ui.layout.theme = theme;
        self.acknowledge_linked_theme_revision();
    }

    pub fn set_chrome_palette(&mut self, palette: ChromePalette, theme: EditorTheme) {
        self.palette = palette;
        self.ui.layout.theme = theme;
        self.acknowledge_linked_theme_revision();
    }

    pub fn layout(&self) -> &StudioDockLayout {
        &self.ui.layout
    }

    pub fn last_ui_composite_ms(&self) -> f64 {
        self.ui.last_ui_composite_ms
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        &mut self.pixels
    }

    pub fn clear(&mut self, color: u32) {
        self.pixels.fill(color);
        self.depth.fill(0.0);
    }

    pub fn clear_depth_rect(&mut self, clip: ClipRect) {
        let x0 = clip.x0.max(0) as usize;
        let y0 = clip.y0.max(0) as usize;
        let x1 = (clip.x1.max(0) as usize).min(self.width);
        let y1 = (clip.y1.max(0) as usize).min(self.height);
        for py in y0..y1 {
            let row = py * self.width;
            self.depth[row + x0..row + x1].fill(0.0);
        }
    }

    #[inline]
    pub fn test_and_set_pixel_z(&mut self, x: i32, y: i32, inv_z: f32, color: u32, clip: ClipRect) {
        if x >= clip.x0 && x < clip.x1 && y >= clip.y0 && y < clip.y1 {
            let idx = y as usize * self.width + x as usize;
            if inv_z > self.depth[idx] {
                self.depth[idx] = inv_z;
                self.pixels[idx] = color;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_triangle_z_clipped(
        &mut self,
        p0: (f32, f32, f32),
        p1: (f32, f32, f32),
        p2: (f32, f32, f32),
        c0: [f32; 3],
        c1: [f32; 3],
        c2: [f32; 3],
        clip: ClipRect,
    ) {
        let min_x = (p0.0.min(p1.0).min(p2.0).floor() as i32).max(clip.x0);
        let max_x = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(clip.x1 - 1);
        let min_y = (p0.1.min(p1.1).min(p2.1).floor() as i32).max(clip.y0);
        let max_y = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(clip.y1 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let area = edge_fn((p0.0, p0.1), (p1.0, p1.1), (p2.0, p2.1));
        if area.abs() < 1e-4 {
            return;
        }
        let inv_area = 1.0 / area.abs();
        let sign = if area > 0.0 { 1.0 } else { -1.0 };
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let row = py as usize * self.width;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let w0 = edge_fn((p1.0, p1.1), (p2.0, p2.1), (fx, fy)) * sign;
                let w1 = edge_fn((p2.0, p2.1), (p0.0, p0.1), (fx, fy)) * sign;
                let w2 = edge_fn((p0.0, p0.1), (p1.0, p1.1), (fx, fy)) * sign;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let b0 = w0 * inv_area;
                    let b1 = w1 * inv_area;
                    let b2 = w2 * inv_area;
                    let inv_z = b0 * p0.2 + b1 * p1.2 + b2 * p2.2;
                    let idx = row + px as usize;
                    if inv_z > self.depth[idx] {
                        self.depth[idx] = inv_z;
                        let r =
                            ((b0 * c0[0] + b1 * c1[0] + b2 * c2[0]).clamp(0.0, 1.0) * 255.0) as u8;
                        let g =
                            ((b0 * c0[1] + b1 * c1[1] + b2 * c2[1]).clamp(0.0, 1.0) * 255.0) as u8;
                        let b =
                            ((b0 * c0[2] + b1 * c1[2] + b2 * c2[2]).clamp(0.0, 1.0) * 255.0) as u8;
                        self.pixels[idx] = rgb(r, g, b);
                    }
                }
            }
        }
    }

    pub fn fnv1a_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &px in &self.pixels {
            for b in px.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    }

    #[inline]
    fn put_pixel(&mut self, x: i32, y: i32, color: u32) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            self.pixels[y as usize * self.width + x as usize] = color;
        }
    }

    #[inline]
    fn full_clip(&self) -> [i32; 4] {
        [0, 0, self.width as i32, self.height as i32]
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let clip = self.full_clip();
        self.ui.vector.fill_rect(
            &mut self.pixels,
            self.width,
            self.height,
            x,
            y,
            w,
            h,
            color,
            clip,
        );
    }

    pub fn fill_rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32) {
        let clip = self.full_clip();
        self.ui.vector.fill_rounded_rect(
            &mut self.pixels,
            self.width,
            self.height,
            x,
            y,
            w,
            h,
            radius,
            color,
            clip,
        );
    }

    pub fn stroke_rounded_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32) {
        let clip = self.full_clip();
        self.ui.vector.stroke_rounded_rect(
            &mut self.pixels,
            self.width,
            self.height,
            x,
            y,
            w,
            h,
            radius,
            color,
            clip,
        );
    }

    pub fn draw_line_clipped(
        &mut self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: u32,
        clip: ClipRect,
    ) {
        self.ui.vector.draw_line_clipped(
            &mut self.pixels,
            self.width,
            self.height,
            x0,
            y0,
            x1,
            y1,
            color,
            [clip.x0, clip.y0, clip.x1, clip.y1],
        );
    }

    pub fn stroke_polygon_clipped(
        &mut self,
        pts: &[(f32, f32)],
        closed: bool,
        stroke_width: f32,
        color: u32,
        clip: ClipRect,
    ) {
        self.ui.vector.stroke_polygon_clipped(
            &mut self.pixels,
            self.width,
            self.height,
            pts,
            closed,
            stroke_width,
            color,
            [clip.x0, clip.y0, clip.x1, clip.y1],
        );
    }

    pub fn blit_rgba_2x(&mut self, dst_x: i32, dst_y: i32, w: usize, h: usize, src: &[[u8; 4]]) {
        for py in 0..h {
            let Some(row_slice) = src.get(py * w..(py + 1) * w) else {
                break;
            };
            for (px, &[r, g, b, _]) in row_slice.iter().enumerate() {
                let col = rgb(r, g, b);
                let dx = dst_x + (px as i32) * 2;
                let dy = dst_y + (py as i32) * 2;
                self.put_pixel(dx, dy, col);
                self.put_pixel(dx + 1, dy, col);
                self.put_pixel(dx, dy + 1, col);
                self.put_pixel(dx + 1, dy + 1, col);
            }
        }
    }

    pub fn fill_triangle_clipped(
        &mut self,
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        color: u32,
        clip: ClipRect,
    ) {
        let min_x = (p0.0.min(p1.0).min(p2.0).floor() as i32).max(clip.x0);
        let max_x = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(clip.x1 - 1);
        let min_y = (p0.1.min(p1.1).min(p2.1).floor() as i32).max(clip.y0);
        let max_y = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(clip.y1 - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let area = edge_fn(p0, p1, p2);
        if area.abs() < 1e-4 {
            return;
        }
        let sign = if area > 0.0 { 1.0 } else { -1.0 };
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let w0 = edge_fn(p1, p2, (fx, fy)) * sign;
                let w1 = edge_fn(p2, p0, (fx, fy)) * sign;
                let w2 = edge_fn(p0, p1, (fx, fy)) * sign;
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    self.put_pixel(px, py, color);
                }
            }
        }
    }

    pub fn measure_text_w(&mut self, text: &str, scale: i32) -> i32 {
        self.ui.text.measure_width(text, scale)
    }

    pub fn draw_text(&mut self, x: i32, y: i32, scale: i32, text: &str, color: u32) {
        let clip = self.full_clip();
        self.ui.text.draw_text(
            &mut self.pixels,
            self.width,
            self.height,
            x,
            y,
            scale,
            text,
            color,
            clip,
        );
    }
}

#[derive(Clone, Copy)]
pub struct ClipRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

#[inline]
fn edge_fn(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
}

pub struct PlaytestOverlay<'a> {
    pub player_pos: [f32; 3],
    pub collected: usize,
    pub total_crystals: usize,
    pub active_entities: &'a [LevelEntity],
}

pub struct ViewportRenderState<'a> {
    pub study: Option<&'a crate::study_panel::StudyPanel>,
    pub game_preview: Option<&'a crate::game_preview::GamePreview>,
    pub active_studio: StudioId,
    pub active_mode: StudioMode,
    pub preset: &'a StudioPreset,
    pub asset_count: usize,
    pub core_copies: usize,
    pub mounted_modes: &'a [StudioMode],
    pub last_outcome: Option<&'a WorkflowOutcome>,
    pub orbit_yaw: f32,
    pub orbit_pitch: f32,
    pub paused: bool,
    pub frame_index: u64,
    pub adaptive_enabled: bool,
    pub adaptive_viz: AdaptiveVizMode,
    pub use_gpu_visbuffer: bool,
    pub gpu_backend_label: &'a str,
    pub gpu_rgba: Option<&'a [u8]>,
    pub sculpt_mode: bool,
    pub brush: SculptBrush,
    pub is_imported_mesh: bool,
    pub imported_geo_overlays: Option<usize>,
    pub use_gpu_two_pass: bool,
    pub last_gpu_cut_stats: Option<GpuDagCutStats>,
    pub interactive: &'a StudioInteractiveState,
    pub sculpt_stamp_count: usize,
    pub mode_status: &'a str,
    pub active_biome_label: &'a str,
    pub timeline_view: &'a TimelineView,
    pub timeline_sample: TimelineDriverSample,
    pub pen_pressure: f32,
    pub pen_active: bool,
    pub last_input_latency_ms: f32,
    pub proc_graph_blend: f64,
    pub proc_graph_solid: f64,
    pub proc_graph_evals: u64,
    pub proc_graph_undo_len: usize,
    pub proc_graph_redo_len: usize,
    pub placement_tool_label: &'a str,
    pub placed_entity_count: usize,
    pub placed_entities: &'a [LevelEntity],
    pub selected_entity_id: Option<u64>,
    pub playtest_overlay: Option<PlaytestOverlay<'a>>,
    pub sculpt_refit_count: u64,
    pub last_refit_us: f64,
    pub camera_zoom: f32,
    pub camera_dist: f32,
    pub viewport_inspector: Option<&'a ViewportInspectorState>,
    pub dag: &'a ClusterDag,
    pub gi_grid: &'a VoxelGiGrid,
    pub cut: &'a CutSelection,
    pub camera_view: &'a CameraView,
}

impl ViewportRenderState<'_> {
    fn showing_motor(&self) -> bool {
        self.showing_fem() && self.interactive.motor.visible()
    }

    fn showing_fem(&self) -> bool {
        self.active_studio == StudioId::SimAnalysis && self.playtest_overlay.is_none()
    }
}

pub fn render_studio_frame(fb: &mut StudioFramebuffer, state: &ViewportRenderState<'_>) {
    render_frame_with_scene(fb, state, None, None, crate::SUN_PRESETS[0].dir);
}

/// Each instance item indexes its own mesh. Single-mesh cluster indices
/// cannot describe this cut, even if the triangle counts happen to match.
type InstanceItems<'a> = (&'a DagScene, &'a InstancedCutSelection);

#[derive(Clone, Copy)]
struct FrameCut<'a> {
    instances: Option<InstanceItems<'a>>,
    warning: Option<&'a str>,
    sun_dir: [f32; 3],
    source_tris: usize,
    active_tris: usize,
    hw: usize,
    sw: usize,
    voxels: usize,
}

pub(crate) fn render_frame_with_scene(
    fb: &mut StudioFramebuffer,
    state: &ViewportRenderState<'_>,
    instances: Option<InstanceItems<'_>>,
    warning: Option<&str>,
    sun_dir: [f32; 3],
) {
    let cut = match instances {
        Some((scene, selected)) => FrameCut {
            instances,
            warning,
            sun_dir,
            source_tris: scene.total_instanced_tri_count(),
            active_tris: selected.active_tris,
            hw: selected.hw_items.len(),
            sw: selected.sw_items.len(),
            voxels: selected.voxel_items.len(),
        },
        None => FrameCut {
            instances,
            warning,
            sun_dir,
            source_tris: state.dag.source_tri_count,
            active_tris: state.cut.active_tris,
            hw: state.cut.hw_clusters.len(),
            sw: state.cut.sw_clusters.len(),
            voxels: state.cut.voxel_bricks.len(),
        },
    };
    fb.sync_linked_theme();
    let p = fb.palette();
    let accent = p.resolve_accent(state.active_studio);
    let bg_rgb = if p.is_default_dark {
        (fb.ui.layout.theme.bg >> 8) | 0xFF00_0000
    } else {
        p.canvas_bg
    };
    fb.clear(bg_rgb);

    let ui_t0 = Instant::now();
    render_top_bar(fb, state.active_studio, accent);
    render_left_inspector(fb, state, accent, cut);
    render_bottom_legend(fb, state, accent);
    let ui_chrome_elapsed = ui_t0.elapsed();

    let vp_3d_elapsed = if state.active_studio == StudioId::Eda && state.playtest_overlay.is_none()
    {
        let start = Instant::now();
        crate::eda_project::present(fb, &state.interactive.eda, state.mode_status);
        start.elapsed()
    } else if state.active_studio == StudioId::DevSelfHost && state.playtest_overlay.is_none() {
        let start = Instant::now();
        crate::dev_session::present(fb, &state.interactive.dev, state.mode_status);
        start.elapsed()
    } else if let Some(study) = state.study {
        let start = Instant::now();
        study.present(fb);
        start.elapsed()
    } else if let Some(preview) = state.game_preview {
        let start = Instant::now();
        preview.present(fb, state.paused);
        start.elapsed()
    } else {
        render_3d_viewport(fb, state, accent, cut)
    };
    let total_ui_ms = (ui_chrome_elapsed + vp_3d_elapsed).as_secs_f64() * 1000.0;
    fb.ui.last_ui_composite_ms = total_ui_ms;
}

fn render_top_bar(fb: &mut StudioFramebuffer, active_studio: StudioId, accent: u32) {
    let p = fb.palette();
    let top_rect = fb.layout().top_bar;
    fb.fill_rect(top_rect.x, top_rect.y, top_rect.w, top_rect.h, p.bar_bg);
    fb.fill_rect(
        top_rect.x,
        top_rect.y + top_rect.h - 1,
        top_rect.w,
        1,
        p.bar_border,
    );

    // Brand badge
    fb.fill_rounded_rect(BRAND_LEFT, 8, BRAND_WIDTH, 36, 6, p.brand_bg);
    fb.stroke_rounded_rect(BRAND_LEFT, 8, BRAND_WIDTH, 36, 6, accent);
    fb.draw_text(BRAND_LEFT + 14, 19, 2, "BROADSWORD", p.brand_text);

    // 9 studio tabs
    for (idx, &studio) in STUDIO_ORDER.iter().enumerate() {
        let (tx, ty, tw, th) = tab_rect(idx);
        let is_active = studio == active_studio;
        let tab_accent = p.resolve_accent(studio);
        let bg = if is_active {
            p.tab_active_bg
        } else {
            p.tab_inactive_bg
        };
        let border = if is_active {
            tab_accent
        } else {
            p.tab_inactive_border
        };
        fb.fill_rounded_rect(tx, ty, tw, th, 6, bg);
        fb.stroke_rounded_rect(tx, ty, tw, th, 6, border);
        if is_active {
            fb.fill_rect(tx + 8, ty + th - 4, tw - 16, 3, tab_accent);
        }
        let label = format!("{}:{}", idx + 1, studio_short_label(studio));
        let text_col = if is_active {
            p.tab_active_text
        } else {
            p.tab_inactive_text
        };
        fb.draw_text(tx + 12, ty + 11, 2, &label, text_col);
    }
}

fn render_left_inspector(
    fb: &mut StudioFramebuffer,
    state: &ViewportRenderState<'_>,
    accent: u32,
    cut: FrameCut<'_>,
) {
    let p = fb.palette();
    let insp = fb.layout().inspector;
    let px = insp.x + 12;
    let py = insp.y + 12;
    let pw = insp.w - 18;
    let ph = insp.h - 18;
    fb.fill_rounded_rect(px, py, pw, ph, 8, p.panel_bg);
    fb.stroke_rounded_rect(px, py, pw, ph, 8, p.panel_border);

    // Header strip
    fb.fill_rounded_rect(px + 10, py + 8, pw - 20, 44, 6, p.header_bg);
    fb.fill_rect(px + 10, py + 8, 4, 44, accent);
    fb.draw_text(px + 22, py + 14, 2, state.preset.title, p.header_title_text);
    let sub = if state.study.is_some() {
        "CAD / RAIL STUDY".into()
    } else if state.showing_motor() {
        "Node 3.22 | Sampled motor".into()
    } else {
        format!(
            "Node {} | Mode {:?}",
            state.preset.roadmap_node, state.active_mode
        )
    };
    fb.draw_text(px + 22, py + 36, 1, &sub, p.header_sub_text);

    if let Some(study) = state.study {
        return study.inspector(fb, state.mode_status, accent);
    }
    // Panels or Interactive Mode UI
    let mut cy = py + 60;
    if has_interactive_panel(state.active_studio) {
        let mode_view = ModePanelView {
            game_visible: state.game_preview.is_some(),
            active_studio: state.active_studio,
            interactive: state.interactive,
            is_imported_mesh: state.is_imported_mesh,
            imported_geo_overlays: state.imported_geo_overlays,
            sculpt_stamp_count: state.sculpt_stamp_count,
            mode_status: state.mode_status,
            active_biome_label: state.active_biome_label,
            timeline_view: state.timeline_view,
            timeline_sample: state.timeline_sample,
            proc_graph_blend: state.proc_graph_blend,
            proc_graph_solid: state.proc_graph_solid,
            proc_graph_evals: state.proc_graph_evals,
            proc_graph_undo_len: state.proc_graph_undo_len,
            proc_graph_redo_len: state.proc_graph_redo_len,
        };
        render_mode_panel(fb, &mode_view, accent);
        if matches!(state.active_studio, StudioId::Eda | StudioId::DevSelfHost) {
            return;
        }
        if state.showing_motor() {
            return crate::motor_panel::inspector(
                fb,
                &state.interactive.motor,
                state.mode_status,
                accent,
            );
        }

        // Compact shared core context card below the interactive panel
        cy = 352;
        fb.draw_text(px + 14, cy, 1, "SHARED CORE CONTEXT", accent);
        cy += 12;
        fb.fill_rounded_rect(px + 12, cy, pw - 24, 56, 6, p.card_bg);
        fb.stroke_rounded_rect(px + 12, cy, pw - 24, 56, 6, p.card_border);
        let copies_col = if state.core_copies == 0 {
            rgb(96, 224, 138)
        } else {
            rgb(245, 88, 88)
        };
        fb.draw_text(
            px + 22,
            cy + 6,
            1,
            &format!(
                "core_copies={} | assets={} | modes={}",
                state.core_copies,
                state.asset_count,
                state.mounted_modes.len()
            ),
            copies_col,
        );
        if let Some(preview) = state.game_preview {
            let mint = rgb(108, 224, 192);
            let text = p.text_or(rgb(198, 209, 230), p.text_secondary);
            fb.draw_text(px + 22, cy + 22, 1, "Hero / Base color", text);
            fb.draw_text(px + 22, cy + 38, 1, crate::session::SOURCE, text);
            cy += 68;
            fb.draw_text(px + 14, cy, 1, "GAME VIEW", accent);
            cy += 14;
            fb.fill_rounded_rect(px + 12, cy, pw - 24, 166, 6, p.card_alt_bg);
            let x = px + 22;
            fb.draw_text(x, cy + 12, 1, "Runner    CPU raster    640 x 360", mint);
            fb.draw_text(
                x,
                cy + 31,
                1,
                &format!("Time   {:.2} s", preview.elapsed_secs()),
                text,
            );
            if let Some(token) = preview.material() {
                let pin = token.revision();
                let info = format!(
                    "Document {}   Source {}   v{}",
                    token.generation(),
                    pin.id.0,
                    pin.version
                );
                fb.draw_text(x, cy + 50, 1, &info, text);
                fb.draw_text(
                    x,
                    cy + 69,
                    1,
                    &format!("SHA-256   {}", &pin.payload_sha256[..16]),
                    text,
                );
            } else {
                fb.draw_text(x, cy + 50, 1, "Material unavailable", rgb(255, 173, 100));
            }
            fb.draw_text(x, cy + 101, 1, "Paint directly on the canvas.", text);
            fb.draw_text(x, cy + 120, 1, "Use 3D HERO for a close view.", text);
            fb.draw_text(x, cy + 139, 1, "SPACE pauses the simulation.", text);
            return;
        }
        fb.draw_text(
            px + 22,
            cy + 22,
            1,
            &format!(
                "yaw={:.2} pitch={:.2} zoom={:.2}x",
                state.orbit_yaw,
                state.orbit_pitch,
                if state.showing_fem() {
                    1.0 / state.camera_zoom
                } else {
                    state.camera_zoom
                }
            ),
            p.text_muted,
        );
        let art_line = if let Some(out) = state.last_outcome {
            truncate_str(
                &format!("art: {} (v{})", out.artifact_uri, out.asset_version),
                42,
            )
        } else {
            "Press [R] to run preset".to_string()
        };
        fb.draw_text(px + 22, cy + 38, 1, &art_line, p.text_secondary);
        cy = 426;
    } else {
        fb.draw_text(px + 14, cy, 1, "ACTIVE STUDIO PANELS", accent);
        cy += 14;
        for panel in state.preset.panels {
            fb.fill_rounded_rect(px + 12, cy, pw - 24, 20, 4, p.panel_item_bg);
            fb.fill_rect(px + 18, cy + 6, 6, 8, accent);
            fb.draw_text(
                px + 32,
                cy + 6,
                1,
                panel,
                p.text_or(rgb(224, 232, 245), p.text_primary),
            );
            cy += 23;
        }

        // Core workspace card
        cy += 6;
        fb.draw_text(px + 14, cy, 1, "SHARED CORE CONTEXT", accent);
        cy += 13;
        fb.fill_rounded_rect(px + 12, cy, pw - 24, 78, 6, p.card_bg);
        fb.stroke_rounded_rect(px + 12, cy, pw - 24, 78, 6, p.card_border);

        let copies_col = if state.core_copies == 0 {
            rgb(96, 224, 138)
        } else {
            rgb(245, 88, 88)
        };
        fb.draw_text(
            px + 22,
            cy + 7,
            1,
            &format!("core_copies = {}", state.core_copies),
            copies_col,
        );
        fb.draw_text(
            px + 22,
            cy + 21,
            1,
            &format!(
                "assets = {} | panels = {}",
                state.asset_count,
                state.mounted_modes.len()
            ),
            p.text_or(rgb(218, 226, 240), p.text_primary),
        );
        fb.draw_text(
            px + 22,
            cy + 35,
            1,
            &format!(
                "orbit yaw={:.2} pitch={:.2}",
                state.orbit_yaw, state.orbit_pitch
            ),
            p.text_muted,
        );
        fb.draw_text(
            px + 22,
            cy + 49,
            1,
            if state.paused {
                "motion = PAUSED"
            } else {
                "motion = ORBITING"
            },
            if state.paused {
                rgb(245, 192, 74)
            } else {
                rgb(112, 212, 245)
            },
        );
        fb.draw_text(
            px + 22,
            cy + 63,
            1,
            &format!(
                "zoom = {:.2}x | dist = {:.1}",
                state.camera_zoom, state.camera_dist
            ),
            p.text_muted,
        );

        // Last workflow outcome card
        cy += 85;
        fb.draw_text(px + 14, cy, 1, "LAST WORKFLOW ARTIFACT", accent);
        cy += 13;
        fb.fill_rounded_rect(px + 12, cy, pw - 24, 70, 6, p.card_bg);
        fb.stroke_rounded_rect(px + 12, cy, pw - 24, 70, 6, p.card_border);
        if let Some(out) = state.last_outcome {
            let uri_line = truncate_str(&out.artifact_uri, 42);
            fb.draw_text(
                px + 22,
                cy + 8,
                1,
                &uri_line,
                p.text_or(rgb(236, 242, 252), p.text_primary),
            );
            fb.draw_text(
                px + 22,
                cy + 23,
                1,
                &format!("studio = {:?} (Node {})", out.studio, out.node),
                p.text_or(rgb(176, 188, 214), p.text_muted),
            );
            fb.draw_text(
                px + 22,
                cy + 38,
                1,
                &format!("asset_version = v{}", out.asset_version),
                p.text_or(rgb(176, 188, 214), p.text_muted),
            );
            fb.draw_text(
                px + 22,
                cy + 53,
                1,
                &format!("hash = 0x{:016x}", out.content_hash),
                accent,
            );
        } else {
            fb.draw_text(
                px + 22,
                cy + 14,
                1,
                "No preset run yet.",
                p.text_or(rgb(160, 170, 190), p.text_muted),
            );
            fb.draw_text(
                px + 22,
                cy + 34,
                1,
                "Press [R] to execute.",
                p.text_or(rgb(200, 210, 230), p.text_secondary),
            );
        }
        cy += 78;
    }

    if state.showing_fem() {
        fem_view::inspector(fb, state, px + 12, cy, pw - 24, accent);
        return;
    }

    if state.active_studio == StudioId::ImageTexture && state.interactive.image_doc.is_some() {
        crate::modes_ui::render_image_layer_pbr_card(fb, state.interactive, accent);
        let done_line1 = truncate_str(state.preset.done_when, 44);
        fb.draw_text(px + 16, py + ph - 18, 1, &done_line1, p.text_subtle);
        return;
    }

    // Adaptive Geometry & GPU VisBuffer telemetry card
    fb.draw_text(px + 14, cy, 1, "ADAPTIVE GEOMETRY + GPU VISBUFFER", accent);
    cy += 13;
    fb.fill_rounded_rect(px + 12, cy, pw - 24, 192, 6, p.card_alt_bg);
    fb.stroke_rounded_rect(px + 12, cy, pw - 24, 192, 6, p.card_border);

    let render_label = if state.use_gpu_visbuffer {
        format!("RENDER: GPU {}", state.gpu_backend_label)
    } else {
        "RENDER: CPU".to_string()
    };
    let render_col = if state.use_gpu_visbuffer {
        rgb(96, 224, 138)
    } else {
        rgb(245, 192, 74)
    };
    fb.draw_text(px + 22, cy + 8, 1, &render_label, render_col);

    let sculpt_label = if state.sculpt_mode {
        "SCULPT: ON (LMB+/SHFT-)"
    } else {
        "SCULPT: OFF ([S])"
    };
    let sculpt_col = if state.sculpt_mode {
        rgb(248, 166, 72)
    } else {
        p.text_muted
    };
    fb.draw_text(px + 22, cy + 23, 1, sculpt_label, sculpt_col);
    fb.draw_text(
        px + 22,
        cy + 38,
        1,
        &format!(
            "DIRTY REFITS: {} | REFIT US: {:.0}",
            state.sculpt_refit_count, state.last_refit_us
        ),
        p.text_primary,
    );

    let adap_label = if state.adaptive_enabled { "ON" } else { "OFF" };
    fb.draw_text(
        px + 22,
        cy + 53,
        1,
        &format!(
            "ADAPTIVE: {} | VIZ: {}",
            adap_label,
            state.adaptive_viz.label()
        ),
        p.text_or(rgb(112, 212, 245), accent),
    );
    fb.draw_text(
        px + 22,
        cy + 68,
        1,
        &match cut.instances {
            Some((scene, _)) => format!(
                "SRC TRIS: {} | INST: {}",
                cut.source_tris,
                scene.instances.len()
            ),
            None => format!(
                "SRC TRIS: {} | LVLS: {}",
                cut.source_tris,
                state.dag.levels.len()
            ),
        },
        p.text_primary,
    );
    fb.draw_text(
        px + 22,
        cy + 83,
        1,
        &format!("ACTIVE CUT TRIS: {}", cut.active_tris),
        p.text_or(rgb(238, 244, 255), p.text_primary),
    );
    fb.draw_text(
        px + 22,
        cy + 98,
        1,
        &format!("CLUSTERS (HW/SW): {}/{}", cut.hw, cut.sw),
        p.text_or(rgb(210, 220, 236), p.text_secondary),
    );
    let vox_col = if cut.voxels > 0 {
        rgb(122, 232, 132)
    } else {
        p.text_muted
    };
    fb.draw_text(
        px + 22,
        cy + 113,
        1,
        &format!("VOXEL BRICKS: {}", cut.voxels),
        vox_col,
    );
    fb.draw_text(
        px + 22,
        cy + 128,
        1,
        &match cut.instances {
            Some((_, selected)) => format!(
                "INST VISIBLE: {} | CULLED: {}",
                selected.visible_instances, selected.culled_instances
            ),
            None => format!(
                "CULLED (F/B/S): {}/{}/{}",
                state.cut.culled_frustum, state.cut.culled_backface, state.cut.culled_subpixel
            ),
        },
        p.text_muted,
    );
    fb.draw_text(
        px + 22,
        cy + 143,
        1,
        &format!(
            "GI GRID: {}x{}x{} BOUNCE: 2",
            state.gi_grid.nx, state.gi_grid.ny, state.gi_grid.nz
        ),
        p.text_or(rgb(142, 198, 168), p.text_secondary),
    );
    fb.draw_text(
        px + 22,
        cy + 158,
        1,
        &format!(
            "R:{:.1} P:{:.0}%{} | {} | LAT:{:.1}MS",
            state.brush.radius,
            state.pen_pressure * 100.0,
            if state.pen_active { "P" } else { "" },
            state.active_biome_label,
            state.last_input_latency_ms
        ),
        p.text_or(rgb(220, 204, 152), p.text_secondary),
    );
    let cut_line = if let Some(stats) = state.last_gpu_cut_stats {
        format!(
            "AG7/8 HW:{} SW:{} VX:{} HZ:{}",
            stats.hw_clusters, stats.sw_clusters, stats.voxel_bricks, stats.hiz_culled
        )
    } else if state.use_gpu_two_pass {
        "AG7/8 2-PASS: READY".to_string()
    } else {
        "AG7/8 2-PASS: OFF".to_string()
    };
    fb.draw_text(
        px + 22,
        cy + 173,
        1,
        &cut_line,
        p.text_or(rgb(124, 218, 245), accent),
    );

    // Done-when footer note
    let done_line1 = truncate_str(state.preset.done_when, 44);
    fb.draw_text(px + 16, py + ph - 18, 1, &done_line1, p.text_subtle);
}

fn render_bottom_legend(fb: &mut StudioFramebuffer, state: &ViewportRenderState<'_>, accent: u32) {
    let p = fb.palette();
    let leg = fb.layout().bottom_legend;
    let lx = leg.x + 12;
    let ly = leg.y + 2;
    let lw = leg.w - 24;
    let lh = leg.h - 12;
    fb.fill_rounded_rect(lx, ly, lw, lh, 6, p.bar_bg);
    fb.stroke_rounded_rect(lx, ly, lw, lh, 6, p.bar_border);
    fb.draw_text(
        lx + 14,
        ly + 14,
        1,
        if state.active_studio == StudioId::Eda && state.playtest_overlay.is_none() {
            "[1-9] Studio    [R] Recheck    [Ctrl+S/O] Quick save / open board    [Esc] Exit"
        } else if state.active_studio == StudioId::DevSelfHost {
            "[Ctrl+S] Save    [Ctrl+J] Jump to error    [LOG] Source / output    [BOOKMARK] Remember saved cursor in scratch"
        } else if state.study.is_some() {
            "[1-9] Studio    [Space] Play / pause    [R] Step    [Ctrl+S/O] Quick save / open    [Esc] Exit"
        } else if state.game_preview.is_some() {
            "[1-9] Studio    [Space] Pause or resume    [Ctrl+Z/Y] Undo or redo    [P] Playtest scene    [Esc] Exit"
        } else if state.showing_motor() {
            "[1-9] Studio   [R] Run from rest   [Wire] Change scope input   [FEM] Return to beam   [Esc] Exit"
        } else if state.showing_fem() {
            "[1-9] Studio   [Drag/Arrows] Orbit   [Wheel] Zoom   [R] Solve   [Esc] Exit"
        } else {
            "[1-9] Studio  [Drag] Orbit  S:SCULPT  M:BIOME  L:SUN  N:ANIM  P:PIE  Ctrl+Z/Y:Undo  Ctrl+S/O/N:Project  Ctrl+L:Lvl  [Esc] Exit"
        },
        p.legend_text,
    );
    for (mode, label, _, rect) in crate::shell_context::view_hitboxes(fb.layout()) {
        crate::modes_ui::draw_button(fb, rect, label, accent, state.active_mode == mode);
    }
    let badge = format!("FRAME {:04}", state.frame_index);
    let badge_w = fb.measure_text_w(&badge, 1);
    fb.draw_text(lx + lw - badge_w - 16, ly + 14, 1, &badge, accent);
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

// ============================================================================
// Software 3D Renderer (Lit Flat-Shaded + Wireframe Studio Scenes)
// ============================================================================

use foundation::vec::Vec3;

#[inline]
fn rotate_y(v: Vec3, angle: f32) -> Vec3 {
    let (s, c) = angle.sin_cos();
    Vec3::new(v.x * c + v.z * s, v.y, -v.x * s + v.z * c)
}

#[inline]
fn rotate_x(v: Vec3, angle: f32) -> Vec3 {
    let (s, c) = angle.sin_cos();
    Vec3::new(v.x, v.y * c - v.z * s, v.y * s + v.z * c)
}

#[derive(Clone, Copy)]
struct Tri3D {
    v: [Vec3; 3],
    base_color: u32,
    edge_color: u32,
}

fn render_3d_viewport(
    fb: &mut StudioFramebuffer,
    state: &ViewportRenderState<'_>,
    accent: u32,
    cut: FrameCut<'_>,
) -> std::time::Duration {
    let t_chrome = Instant::now();
    let p = fb.palette();
    let vp_rect = fb.layout().viewport;
    let vx = vp_rect.x + 6;
    let vy = vp_rect.y + 12;
    let vw = vp_rect.w - 18;
    let vh = vp_rect.h - 18;

    fb.fill_rounded_rect(vx, vy, vw, vh, 8, p.viewport_bg);
    fb.stroke_rounded_rect(vx, vy, vw, vh, 8, p.panel_border);
    if state.showing_motor() {
        crate::motor_panel::plot(
            fb,
            &state.interactive.motor,
            crate::modes_ui::UiRect::new(vx, vy, vw, vh),
            accent,
        );
        return t_chrome.elapsed();
    }

    let clip = ClipRect {
        x0: VIEWPORT_RECT.0,
        y0: VIEWPORT_RECT.1,
        x1: VIEWPORT_RECT.0 + VIEWPORT_RECT.2,
        y1: VIEWPORT_RECT.1 + VIEWPORT_RECT.3,
    };

    // Header bar inside viewport
    fb.fill_rect(vx + 2, vy + 2, vw - 4, 28, p.viewport_header_bg);
    fb.fill_rect(vx + 2, vy + 30, vw - 4, 1, p.viewport_header_border);
    fb.draw_text(
        vx + 14,
        vy + 12,
        1,
        &format!("3D VIEWPORT // {}", state.preset.title.to_ascii_uppercase()),
        accent,
    );
    let show_fem = state.showing_fem();
    let hdr_right = if show_fem {
        format!(
            "FEM PREVIEW  |  ORTHOGRAPHIC  |  {:.2}x",
            1.0 / state.camera_zoom
        )
    } else if let Some(insp) = state.viewport_inspector
        && insp.quality_mode == ViewportQualityMode::PathTraced
    {
        format!(
            "PATHTRACED [{}] | {} | {} | SPP {}/{} | EV {:+.1}",
            insp.accum.active_rt_backend,
            insp.aov_mode.label(),
            if insp.lighting.aces_ocio_enabled {
                "ACES2.0"
            } else {
                "FILMIC"
            },
            insp.accum.accumulated_spp,
            insp.accum.target_spp,
            insp.lighting.exposure_ev
        )
    } else if state.adaptive_enabled {
        format!(
            "{} | SCULPT:{} | VIZ:{} | ZOOM {:.2}x",
            if state.use_gpu_visbuffer {
                "GPU VISBUFFER"
            } else {
                "CPU FALLBACK"
            },
            if state.sculpt_mode { "ON" } else { "OFF" },
            state.adaptive_viz.label(),
            state.camera_zoom
        )
    } else {
        format!("MODE: {:?} | YAW {:.2}", state.active_mode, state.orbit_yaw)
    };
    let hdr_right_w = fb.measure_text_w(&hdr_right, 1);
    fb.draw_text(
        vx + vw - (hdr_right_w + 14),
        vy + 12,
        1,
        &hdr_right,
        p.text_muted,
    );
    let mut ui_elapsed = t_chrome.elapsed();

    if show_fem {
        fem_view::render(fb, state, clip);
        return ui_elapsed;
    }
    if state.adaptive_enabled {
        ui_elapsed += render_adaptive_viewport(fb, state, accent, cut, clip);
        return ui_elapsed;
    }

    let cx = vx as f32 + vw as f32 * 0.5;
    let cy = vy as f32 + vh as f32 * 0.52;
    let fov = 560.0_f32;
    let cam_dist = 5.4_f32;

    let transform = |p: Vec3| -> Vec3 { rotate_x(rotate_y(p, state.orbit_yaw), state.orbit_pitch) };
    let project = |p: Vec3| -> Option<(f32, f32, f32)> {
        let z_cam = cam_dist - p.z;
        if z_cam <= 0.4 {
            return None;
        }
        let inv = fov / z_cam;
        Some((cx + p.x * inv, cy - p.y * inv, z_cam))
    };

    // Floor perspective grid at y = -1.25
    let grid_col = p.grid_line;
    let axis_col = scale_color(accent, 0.55);
    for i in -5..=5 {
        let f = i as f32 * 0.45;
        let col = if i == 0 { axis_col } else { grid_col };
        let a = transform(Vec3::new(f, -1.25, -2.25));
        let b = transform(Vec3::new(f, -1.25, 2.25));
        if let (Some(pa), Some(pb)) = (project(a), project(b)) {
            fb.draw_line_clipped(
                pa.0 as i32,
                pa.1 as i32,
                pb.0 as i32,
                pb.1 as i32,
                col,
                clip,
            );
        }
        let c = transform(Vec3::new(-2.25, -1.25, f));
        let d = transform(Vec3::new(2.25, -1.25, f));
        if let (Some(pc), Some(pd)) = (project(c), project(d)) {
            fb.draw_line_clipped(
                pc.0 as i32,
                pc.1 as i32,
                pd.0 as i32,
                pd.1 as i32,
                col,
                clip,
            );
        }
    }

    let mut tris = Vec::with_capacity(128);
    build_studio_scene(state.active_studio, accent, &mut tris);

    let key_light = Vec3::new(0.55, 0.78, 0.65).normalize();
    let rim_light = Vec3::new(-0.7, 0.35, -0.5).normalize();

    struct ProjectedTri {
        p: [(f32, f32); 3],
        depth: f32,
        fill_col: u32,
        edge_col: u32,
    }

    let mut draw_list = Vec::with_capacity(tris.len());
    for tri in tris {
        let tv0 = transform(tri.v[0]);
        let tv1 = transform(tri.v[1]);
        let tv2 = transform(tri.v[2]);
        let normal = (tv1 - tv0)
            .cross(tv2 - tv0)
            .try_normalize(1e-6)
            .unwrap_or(Vec3::Y);
        // Backface cull in view space (camera looks toward -Z from +Z)
        let view_dir = Vec3::new(-tv0.x, -tv0.y, cam_dist - tv0.z).normalize();
        if normal.dot(view_dir) <= -0.05 {
            continue;
        }
        let (Some(p0), Some(p1), Some(p2)) = (project(tv0), project(tv1), project(tv2)) else {
            continue;
        };
        let diff_key = normal.dot(key_light).max(0.0);
        let diff_rim = normal.dot(rim_light).max(0.0) * 0.30;
        let intensity = (0.28 + diff_key * 0.72 + diff_rim).clamp(0.20, 1.15);
        let fill_col = scale_color(tri.base_color, intensity);
        let depth = (p0.2 + p1.2 + p2.2) / 3.0;
        draw_list.push(ProjectedTri {
            p: [(p0.0, p0.1), (p1.0, p1.1), (p2.0, p2.1)],
            depth,
            fill_col,
            edge_col: tri.edge_color,
        });
    }

    // Painter's algorithm: farthest first
    draw_list.sort_by(|a, b| b.depth.total_cmp(&a.depth));
    for item in draw_list {
        fb.fill_triangle_clipped(item.p[0], item.p[1], item.p[2], item.fill_col, clip);
        fb.draw_line_clipped(
            item.p[0].0 as i32,
            item.p[0].1 as i32,
            item.p[1].0 as i32,
            item.p[1].1 as i32,
            item.edge_col,
            clip,
        );
        fb.draw_line_clipped(
            item.p[1].0 as i32,
            item.p[1].1 as i32,
            item.p[2].0 as i32,
            item.p[2].1 as i32,
            item.edge_col,
            clip,
        );
        fb.draw_line_clipped(
            item.p[2].0 as i32,
            item.p[2].1 as i32,
            item.p[0].0 as i32,
            item.p[0].1 as i32,
            item.edge_col,
            clip,
        );
    }
    ui_elapsed
}

struct CamBasis {
    eye: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    forward: [f32; 3],
    cx: f32,
    cy: f32,
    proj_scale: f32,
}

impl CamBasis {
    fn from_camera(view: &CameraView, clip: ClipRect) -> Self {
        let f = norm3(view.forward, [0.0, 0.0, -1.0]);
        let world_up = if f[1].abs() > 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let right = norm3(cross_arr(f, world_up), [1.0, 0.0, 0.0]);
        let up = cross_arr(right, f);
        let half_v = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
        let clip_w = (clip.x1 - clip.x0).max(1) as f32;
        let clip_h = (clip.y1 - clip.y0).max(1) as f32;
        Self {
            eye: view.eye,
            right,
            up,
            forward: f,
            cx: clip.x0 as f32 + clip_w * 0.5,
            cy: clip.y0 as f32 + clip_h * 0.5,
            proj_scale: clip_h / (2.0 * half_v),
        }
    }

    #[inline]
    fn project(&self, p: [f32; 3]) -> Option<(f32, f32, f32)> {
        let rel = [p[0] - self.eye[0], p[1] - self.eye[1], p[2] - self.eye[2]];
        let z_cam = dot_arr(rel, self.forward);
        if z_cam <= 0.15 {
            return None;
        }
        let x_cam = dot_arr(rel, self.right);
        let y_cam = dot_arr(rel, self.up);
        let inv_z = 1.0 / z_cam;
        Some((
            self.cx + x_cam * inv_z * self.proj_scale,
            self.cy - y_cam * inv_z * self.proj_scale,
            inv_z,
        ))
    }
}

#[inline]
fn dot_arr(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross_arr(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm3(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let l2 = dot_arr(v, v);
    if l2 > 1e-12 {
        let inv = 1.0 / l2.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

fn cluster_palette_color(id: usize, is_sw: bool, is_foliage: bool) -> [f32; 3] {
    let mut x = (id as u64)
        .wrapping_add(1)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    let mut r = 0.25 + ((x & 0xFF) as f32 / 255.0) * 0.72;
    let mut g = 0.25 + (((x >> 8) & 0xFF) as f32 / 255.0) * 0.72;
    let mut b = 0.25 + (((x >> 16) & 0xFF) as f32 / 255.0) * 0.72;
    if is_foliage {
        g = (g * 0.75 + 0.25).min(0.98);
    }
    if is_sw {
        r = (r * 0.85 + 0.12).min(0.98);
        b = (b * 0.85 + 0.12).min(0.98);
    }
    [r, g, b]
}

struct ShadeCtx<'a> {
    cluster_id: usize,
    is_sw: bool,
    is_foliage: bool,
    viz: AdaptiveVizMode,
    gi_grid: &'a VoxelGiGrid,
    sun_dir: [f32; 3],
}

fn shade_adaptive_vertex(
    pos: [f32; 3],
    norm: [f32; 3],
    albedo: [f32; 3],
    ctx: &ShadeCtx<'_>,
) -> [f32; 3] {
    let raw_ndotl = dot_arr(norm, ctx.sun_dir);
    let ndotl = if ctx.is_foliage {
        raw_ndotl.abs().max(0.22)
    } else {
        raw_ndotl.max(0.0)
    };
    match ctx.viz {
        AdaptiveVizMode::LitGi => {
            let sun_rad = [1.15_f32, 1.08, 0.96];
            let gi = ctx.gi_grid.sample_irradiance(pos, norm);
            let mut out = [0.0_f32; 3];
            for k in 0..3 {
                let sky_base = [0.06, 0.08, 0.12][k];
                let irr = sun_rad[k] * ndotl + gi[k] * 0.42 + sky_base;
                let lit = albedo[k] * irr;
                out[k] = (lit / (1.0 + 0.35 * lit)).clamp(0.0, 1.0);
            }
            out
        }
        AdaptiveVizMode::ClusterIds => {
            let pal = cluster_palette_color(ctx.cluster_id, ctx.is_sw, ctx.is_foliage);
            let shade = 0.52 + 0.48 * ndotl;
            [
                (pal[0] * shade).clamp(0.0, 1.0),
                (pal[1] * shade).clamp(0.0, 1.0),
                (pal[2] * shade).clamp(0.0, 1.0),
            ]
        }
        AdaptiveVizMode::VoxelFarField => {
            let shade = 0.42 + 0.48 * ndotl;
            let tint = if ctx.is_foliage {
                [0.14, 0.46, 0.20]
            } else {
                [0.24, 0.30, 0.38]
            };
            [
                ((albedo[0] * 0.55 + tint[0] * 0.45) * shade).clamp(0.0, 1.0),
                ((albedo[1] * 0.55 + tint[1] * 0.45) * shade).clamp(0.0, 1.0),
                ((albedo[2] * 0.55 + tint[2] * 0.45) * shade).clamp(0.0, 1.0),
            ]
        }
        AdaptiveVizMode::GiRadiance => {
            let gi = ctx.gi_grid.sample_irradiance(pos, norm);
            let boost = 0.75 + 0.25 * norm[1].max(0.0);
            [
                (gi[0] * boost / (1.0 + gi[0] * boost)).clamp(0.0, 1.0),
                (gi[1] * boost / (1.0 + gi[1] * boost)).clamp(0.0, 1.0),
                (gi[2] * boost / (1.0 + gi[2] * boost)).clamp(0.0, 1.0),
            ]
        }
    }
}

fn render_adaptive_viewport(
    fb: &mut StudioFramebuffer,
    state: &ViewportRenderState<'_>,
    accent: u32,
    cut: FrameCut<'_>,
    clip: ClipRect,
) -> std::time::Duration {
    let expected_bytes = (VIEWPORT_3D_W as usize) * (VIEWPORT_3D_H as usize) * 4;
    if let Some(rgba_bytes) = state.gpu_rgba.filter(|b| b.len() == expected_bytes) {
        let fb_w = fb.width();
        let fb_pixels = fb.pixels_mut();
        let vw = VIEWPORT_3D_W as usize;
        let vh = VIEWPORT_3D_H as usize;
        let vx0 = VIEWPORT_RECT.0 as usize;
        let vy0 = VIEWPORT_RECT.1 as usize;
        for py in 0..vh {
            let dst_row = (vy0 + py) * fb_w + vx0;
            let src_row = py * vw * 4;
            for px in 0..vw {
                let si = src_row + px * 4;
                fb_pixels[dst_row + px] = rgba(
                    rgba_bytes[si],
                    rgba_bytes[si + 1],
                    rgba_bytes[si + 2],
                    rgba_bytes[si + 3],
                );
            }
        }
    } else {
        render_adaptive_cpu_fallback(fb, state, accent, clip, cut);
    }

    let t_ui = Instant::now();
    render_entity_overlays(fb, state, clip);
    if let Some(insp) = state.viewport_inspector
        && insp.quality_mode == ViewportQualityMode::PathTraced
    {
        render_transform_gizmo_overlay(fb, state, insp, clip);
    }

    // Compact live Adaptive Cut HUD pill inside bottom-left of 3D viewport
    let hud_x = clip.x0 + 10;
    let hud_y = clip.y1 - 28;
    let hud_text = if let Some(insp) = state.viewport_inspector
        && insp.quality_mode == ViewportQualityMode::PathTraced
    {
        let sel_str = if let Some(ref tr) = insp.selected_transform {
            format!(
                "SEL:{}({:.2},{:.2},{:.2})",
                tr.name, tr.translation[0], tr.translation[1], tr.translation[2]
            )
        } else {
            "SEL:NONE".to_string()
        };
        format!(
            "{} | GIZMO:{} | {} | {:.1}ms ({:.1}Mr/s) | WATCH:{} | JOBS:{}",
            insp.accum.active_rt_backend,
            insp.gizmo_mode.label(),
            sel_str,
            insp.accum.last_pass_ms,
            insp.accum.last_mrays_per_sec,
            insp.watcher.reload_count,
            insp.background_jobs.len()
        )
    } else if let Some(ref pie) = state.playtest_overlay {
        format!(
            "PIE PLAYTEST {}/{} | MOVE:WASD/X | P:EXIT | {} | TRIS {}/{}",
            pie.collected,
            pie.total_crystals,
            if state.use_gpu_visbuffer && state.gpu_rgba.is_some() {
                "GPU"
            } else {
                "CPU"
            },
            cut.active_tris,
            cut.source_tris
        )
    } else {
        format!(
            "{} | TOOL:{} | ENTITIES:{} | CUT: HW {} | SW {} | VOX {} | TRIS {}/{}",
            if state.use_gpu_visbuffer && state.gpu_rgba.is_some() {
                "GPU"
            } else {
                "CPU"
            },
            state.placement_tool_label,
            state.placed_entity_count,
            cut.hw,
            cut.sw,
            cut.voxels,
            cut.active_tris,
            cut.source_tris
        )
    };
    let p = fb.palette();
    let hud_text_w = fb.measure_text_w(&hud_text, 1);
    let hud_w = (hud_text_w + 18).min(clip.x1 - clip.x0 - 20);
    fb.fill_rounded_rect(hud_x, hud_y, hud_w, 20, 4, p.hud_bg);
    fb.stroke_rounded_rect(hud_x, hud_y, hud_w, 20, 4, accent);
    fb.draw_text(hud_x + 9, hud_y + 6, 1, &hud_text, p.hud_text);
    if let Some(warning) = cut.warning {
        // Full adapter errors can include paths and driver diagnostics.
        // Keep the fixed, readable summary in the viewport.
        let text = warning
            .split_once(": ")
            .map_or(warning, |(summary, _)| summary);
        let width = fb.measure_text_w(text, 1) + 18;
        fb.fill_rounded_rect(hud_x, hud_y - 24, width, 20, 4, p.hud_bg);
        fb.stroke_rounded_rect(hud_x, hud_y - 24, width, 20, 4, accent);
        fb.draw_text(hud_x + 9, hud_y - 18, 1, text, p.hud_text);
    }
    t_ui.elapsed()
}

fn render_entity_overlays(
    fb: &mut StudioFramebuffer,
    state: &ViewportRenderState<'_>,
    clip: ClipRect,
) {
    let cam = CamBasis::from_camera(state.camera_view, clip);
    let entities = state
        .playtest_overlay
        .as_ref()
        .map_or(state.placed_entities, |pie| pie.active_entities);

    for ent in entities {
        let base = ent.pos;
        let top = [base[0], base[1] + 2.4, base[2]];
        let (Some(p_base), Some(p_top)) = (cam.project(base), cam.project(top)) else {
            continue;
        };
        let cx = p_top.0 as i32;
        let cy = p_top.1 as i32;
        if cx < clip.x0 || cx >= clip.x1 || cy < clip.y0 || cy >= clip.y1 {
            continue;
        }
        let col = match ent.kind {
            LevelEntityKind::Crystal => rgb(255, 224, 72),
            LevelEntityKind::PatrolDrone => rgb(255, 108, 64),
            LevelEntityKind::PlayerSpawn => rgb(92, 235, 160),
            LevelEntityKind::Prop => rgb(88, 206, 228),
        };
        fb.draw_line_clipped(p_base.0 as i32, p_base.1 as i32, cx, cy, col, clip);
        let r = 6.0_f32;
        let fcx = cx as f32 + 0.5;
        let fcy = cy as f32 + 0.5;
        fb.stroke_polygon_clipped(
            &[
                (fcx, fcy - r),
                (fcx + r, fcy),
                (fcx, fcy + r),
                (fcx - r, fcy),
            ],
            true,
            1.4,
            col,
            clip,
        );

        if state.playtest_overlay.is_none() && state.selected_entity_id == Some(ent.id) {
            let sr = 10.0_f32;
            let sel_col = rgb(255, 255, 255);
            fb.stroke_polygon_clipped(
                &[
                    (fcx - sr, fcy - sr),
                    (fcx + sr, fcy - sr),
                    (fcx + sr, fcy + sr),
                    (fcx - sr, fcy + sr),
                ],
                true,
                1.4,
                sel_col,
                clip,
            );
            let label = format!("#{}", ent.id);
            let lx = (cx + 12).min(clip.x1 - 32);
            let ly = (cy - 4).clamp(clip.y0 + 4, clip.y1 - 14);
            fb.draw_text(lx, ly, 1, &label, sel_col);
        }
    }

    if let Some(ref pie) = state.playtest_overlay {
        let base = pie.player_pos;
        let head = [base[0], base[1] + 2.6, base[2]];
        if let (Some(pb), Some(ph)) = (cam.project(base), cam.project(head)) {
            let px = ph.0 as i32;
            let py = ph.1 as i32;
            let p_col = rgb(92, 235, 160);
            fb.draw_line_clipped(pb.0 as i32, pb.1 as i32, px, py, p_col, clip);
            if px >= clip.x0 + 6 && px < clip.x1 - 6 && py >= clip.y0 + 6 && py < clip.y1 - 6 {
                fb.fill_rect(px - 4, py - 4, 9, 9, p_col);
                let fpx = px as f32 + 0.5;
                let fpy = py as f32 + 0.5;
                fb.stroke_polygon_clipped(
                    &[
                        (fpx - 6.0, fpy - 6.0),
                        (fpx + 6.0, fpy - 6.0),
                        (fpx + 6.0, fpy + 6.0),
                        (fpx - 6.0, fpy + 6.0),
                    ],
                    true,
                    1.2,
                    rgb(255, 255, 255),
                    clip,
                );
            }
        }
    }
}

fn render_transform_gizmo_overlay(
    fb: &mut StudioFramebuffer,
    state: &ViewportRenderState<'_>,
    insp: &ViewportInspectorState,
    clip: ClipRect,
) {
    let Some(ref tr) = insp.selected_transform else {
        return;
    };
    let cam = CamBasis::from_camera(state.camera_view, clip);
    let origin = tr.translation;
    let Some(p0) = cam.project(origin) else {
        return;
    };
    let axis_len = 0.65_f32;
    let axes = [
        (
            [origin[0] + axis_len, origin[1], origin[2]],
            rgb(245, 76, 76),
            "X",
        ),
        (
            [origin[0], origin[1] + axis_len, origin[2]],
            rgb(88, 232, 118),
            "Y",
        ),
        (
            [origin[0], origin[1], origin[2] + axis_len],
            rgb(82, 168, 250),
            "Z",
        ),
    ];
    for (tip, col, lbl) in axes {
        if let Some(p1) = cam.project(tip) {
            fb.draw_line_clipped(
                p0.0 as i32,
                p0.1 as i32,
                p1.0 as i32,
                p1.1 as i32,
                col,
                clip,
            );
            let tx = (p1.0 as i32 + 4).clamp(clip.x0, clip.x1 - 16);
            let ty = (p1.1 as i32 - 5).clamp(clip.y0, clip.y1 - 12);
            fb.draw_text(tx, ty, 1, lbl, col);
        }
    }
    let cx = p0.0 as i32;
    let cy = p0.1 as i32;
    if cx >= clip.x0 + 6 && cx < clip.x1 - 6 && cy >= clip.y0 + 6 && cy < clip.y1 - 6 {
        let mode_col = match insp.gizmo_mode {
            TransformGizmoMode::Select => rgb(230, 236, 248),
            TransformGizmoMode::Translate => rgb(250, 214, 88),
            TransformGizmoMode::Rotate => rgb(120, 224, 250),
            TransformGizmoMode::Scale => rgb(244, 134, 212),
        };
        fb.fill_rect(cx - 3, cy - 3, 7, 7, mode_col);
    }
}

fn render_adaptive_cpu_fallback(
    fb: &mut StudioFramebuffer,
    state: &ViewportRenderState<'_>,
    accent: u32,
    clip: ClipRect,
    cut: FrameCut<'_>,
) {
    let instances = cut.instances;
    let cam = CamBasis::from_camera(state.camera_view, clip);
    fb.clear_depth_rect(clip);

    // Subtle atmospheric horizon / reference floor grid at y = -0.5.
    let grid_col = fb.palette().adaptive_grid_line;
    let axis_col = scale_color(accent, 0.45);
    for i in -4..=4 {
        let f = i as f32 * 12.0;
        let col = if i == 0 { axis_col } else { grid_col };
        if let (Some(pa), Some(pb)) = (cam.project([f, -0.5, -48.0]), cam.project([f, -0.5, 48.0]))
        {
            fb.draw_line_clipped(
                pa.0 as i32,
                pa.1 as i32,
                pb.0 as i32,
                pb.1 as i32,
                col,
                clip,
            );
        }
        if let (Some(pc), Some(pd)) = (cam.project([-48.0, -0.5, f]), cam.project([48.0, -0.5, f]))
        {
            fb.draw_line_clipped(
                pc.0 as i32,
                pc.1 as i32,
                pd.0 as i32,
                pd.1 as i32,
                col,
                clip,
            );
        }
    }

    let sun_dir = norm3(cut.sun_dir, [0.0, 1.0, 0.0]);
    let mut proj_verts: Vec<Option<(f32, f32, f32)>> = Vec::with_capacity(128);
    let mut vert_cols: Vec<[f32; 3]> = Vec::with_capacity(128);

    // For the diagnostic view, use the same packed mesh offsets and instance
    // index as dag_compact.wgsl and visbuffer.wgsl. Local cluster zero from
    // two draws must not look like one continuous cluster.
    let mut offsets = Vec::new();
    if let Some((scene, _)) = instances
        && state.adaptive_viz == AdaptiveVizMode::ClusterIds
    {
        let (mut clusters, mut voxels) = (0, 0);
        for slot in &scene.meshes {
            offsets.push((clusters, voxels));
            clusters += slot.dag.clusters.len();
            voxels += slot.dag.voxels.len();
        }
    }
    let diagnostic_id = |instance: Option<(&DagInstance, usize)>, local: usize, voxel: bool| {
        let Some((inst, index)) = instance else {
            return local;
        };
        let Some(&(clusters, bricks)) = offsets.get(inst.mesh_id) else {
            return local;
        };
        let global = local + if voxel { bricks } else { clusters };
        let id = (global as u32) ^ (index as u32).wrapping_mul(0x9e37_79b9);
        (if voxel { id | 0x8000_0000 } else { id }) as usize
    };

    // Decode only the selected clusters. Never expand a shared mesh into a
    // second full DAG or reinterpret another scene's cluster indices.
    let mut draw = |fb: &mut StudioFramebuffer,
                    dag: &ClusterDag,
                    cid: usize,
                    is_sw: bool,
                    instance: Option<(&DagInstance, usize)>| {
        let c = &dag.clusters[cid];
        let ctx = ShadeCtx {
            cluster_id: diagnostic_id(instance, cid, false),
            is_sw,
            is_foliage: c.is_foliage,
            viz: state.adaptive_viz,
            gi_grid: state.gi_grid,
            sun_dir,
        };
        proj_verts.clear();
        vert_cols.clear();
        for vi in 0..c.verts_q.len() {
            let mut pos = c.decode_vertex_pos(vi);
            let mut norm = c.decode_vertex_normal(vi);
            let mut albedo = c.colors.get(vi).copied().unwrap_or([0.6, 0.6, 0.6]);
            if let Some((instance, _)) = instance {
                pos = world_point(instance, pos);
                norm = world_normal(instance, norm);
                albedo = tinted(instance, albedo);
            }
            proj_verts.push(cam.project(pos));
            vert_cols.push(shade_adaptive_vertex(pos, norm, albedo, &ctx));
        }
        for &[ia, ib, ic] in &c.tris {
            let (a, b, d) = (ia as usize, ib as usize, ic as usize);
            let (Some(p0), Some(p1), Some(p2)) = (proj_verts[a], proj_verts[b], proj_verts[d])
            else {
                continue;
            };
            fb.fill_triangle_z_clipped(p0, p1, p2, vert_cols[a], vert_cols[b], vert_cols[d], clip);
        }
    };
    if let Some((scene, selected)) = instances {
        for (items, sw) in [(&selected.hw_items, false), (&selected.sw_items, true)] {
            for &(index, cid) in items {
                let instance = &scene.instances[index];
                draw(
                    fb,
                    &scene.meshes[instance.mesh_id].dag,
                    cid,
                    sw,
                    Some((instance, index)),
                );
            }
        }
    } else {
        for (items, sw) in [
            (&state.cut.hw_clusters, false),
            (&state.cut.sw_clusters, true),
        ] {
            for &cid in items {
                draw(fb, state.dag, cid, sw, None);
            }
        }
    }

    let raster = VoxelRaster {
        cam: &cam,
        viz: state.adaptive_viz,
        gi_grid: state.gi_grid,
        sun_dir,
        clip,
    };
    let mut draw_brick =
        |dag: &ClusterDag, idx: usize, wire_only: bool, instance: Option<(&DagInstance, usize)>| {
            if let Some(brick) = dag.voxels.get(idx) {
                let id = diagnostic_id(instance, idx, true);
                rasterize_voxel_brick(
                    fb,
                    &raster,
                    brick,
                    id,
                    wire_only,
                    instance.map(|(inst, _)| inst),
                );
            }
        };
    // In VoxelFarField preview, show paired bricks when the cut has no
    // far-field items. The brick and its orientation belong to the same instance.
    if let Some((scene, selected)) = instances {
        for &(index, brick) in &selected.voxel_items {
            let instance = &scene.instances[index];
            draw_brick(
                &scene.meshes[instance.mesh_id].dag,
                brick,
                false,
                Some((instance, index)),
            );
        }
        if selected.voxel_items.is_empty() && state.adaptive_viz == AdaptiveVizMode::VoxelFarField {
            for &(index, cid) in selected.hw_items.iter().chain(&selected.sw_items) {
                let instance = &scene.instances[index];
                let dag = &scene.meshes[instance.mesh_id].dag;
                if let Some(brick) = dag.clusters[cid].voxel_brick_idx {
                    draw_brick(dag, brick, true, Some((instance, index)));
                }
            }
        }
    } else {
        for &bi in &state.cut.voxel_bricks {
            draw_brick(state.dag, bi, false, None);
        }
        if state.cut.voxel_bricks.is_empty() && state.adaptive_viz == AdaptiveVizMode::VoxelFarField
        {
            for &cid in state.cut.hw_clusters.iter().chain(&state.cut.sw_clusters) {
                if let Some(bi) = state.dag.clusters[cid].voxel_brick_idx {
                    draw_brick(state.dag, bi, true, None);
                }
            }
        }
    }
}

// DagInstance stores a column-major translation, yaw and uniform scale.
fn world_direction(instance: &DagInstance, v: [f32; 3]) -> [f32; 3] {
    let m = &instance.model_matrix;
    std::array::from_fn(|i| m[0][i] * v[0] + m[1][i] * v[1] + m[2][i] * v[2])
}

fn world_point(instance: &DagInstance, v: [f32; 3]) -> [f32; 3] {
    let p = world_direction(instance, v);
    std::array::from_fn(|i| p[i] + instance.model_matrix[3][i])
}

fn world_normal(instance: &DagInstance, v: [f32; 3]) -> [f32; 3] {
    norm3(world_direction(instance, v), [0., 1., 0.])
}

fn tinted(instance: &DagInstance, color: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| color[i] * instance.color_tint[i])
}

struct VoxelRaster<'a> {
    cam: &'a CamBasis,
    viz: AdaptiveVizMode,
    gi_grid: &'a VoxelGiGrid,
    sun_dir: [f32; 3],
    clip: ClipRect,
}

fn rasterize_voxel_brick(
    fb: &mut StudioFramebuffer,
    raster: &VoxelRaster<'_>,
    local: &VoxelBrickLod,
    brick_idx: usize,
    wire_only: bool,
    instance: Option<&DagInstance>,
) {
    let VoxelRaster {
        cam,
        viz,
        gi_grid,
        sun_dir,
        clip,
    } = *raster;
    let transformed;
    let brick = if let Some(inst) = instance {
        transformed = VoxelBrickLod {
            center: world_point(inst, local.center),
            mean_normal: world_normal(inst, local.mean_normal),
            mean_albedo: tinted(inst, local.mean_albedo),
            half_extent: local.half_extent * inst.uniform_scale,
            ..local.clone()
        };
        &transformed
    } else {
        local
    };
    let factor = if viz == AdaptiveVizMode::VoxelFarField {
        0.92
    } else {
        0.98
    };
    let world_radius = brick.half_extent * factor;
    if world_radius <= 1e-4 {
        return;
    }
    let r = local.half_extent * factor;
    let c = local.center;
    let corners = [
        [c[0] - r, c[1] - r, c[2] - r], // 0: ---
        [c[0] + r, c[1] - r, c[2] - r], // 1: +--
        [c[0] + r, c[1] + r, c[2] - r], // 2: ++-
        [c[0] - r, c[1] + r, c[2] - r], // 3: -+-
        [c[0] - r, c[1] - r, c[2] + r], // 4: --+
        [c[0] + r, c[1] - r, c[2] + r], // 5: +-+
        [c[0] + r, c[1] + r, c[2] + r], // 6: +++
        [c[0] - r, c[1] + r, c[2] + r], // 7: -++
    ];
    let mut proj = [None; 8];
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for i in 0..8 {
        let point = instance.map_or(corners[i], |inst| world_point(inst, corners[i]));
        proj[i] = cam.project(point);
        if let Some((sx, sy, _)) = proj[i] {
            min_x = min_x.min(sx);
            max_x = max_x.max(sx);
            min_y = min_y.min(sy);
            max_y = max_y.max(sy);
        }
    }

    let c = brick.center;
    // Sub-2px distant brick fallback: plot depth-tested center pixel so far bricks stay visible.
    if !wire_only
        && min_x.is_finite()
        && (max_x - min_x) < 1.8
        && (max_y - min_y) < 1.8
        && let Some((cx, cy, inv_z)) = cam.project(c)
    {
        let col_f = voxel_face_color(brick, brick_idx, 2, [0.0, 1.0, 0.0], viz, gi_grid, sun_dir);
        let col = rgb(
            (col_f[0] * 255.0) as u8,
            (col_f[1] * 255.0) as u8,
            (col_f[2] * 255.0) as u8,
        );
        fb.test_and_set_pixel_z(cx.round() as i32, cy.round() as i32, inv_z, col, clip);
        return;
    }

    const FACES: [([usize; 4], [f32; 3], usize); 6] = [
        ([1, 5, 6, 2], [1.0, 0.0, 0.0], 0),  // +X
        ([4, 0, 3, 7], [-1.0, 0.0, 0.0], 1), // -X
        ([3, 2, 6, 7], [0.0, 1.0, 0.0], 2),  // +Y
        ([4, 5, 1, 0], [0.0, -1.0, 0.0], 3), // -Y
        ([4, 7, 6, 5], [0.0, 0.0, 1.0], 4),  // +Z
        ([0, 1, 2, 3], [0.0, 0.0, -1.0], 5), // -Z
    ];

    let to_eye = [cam.eye[0] - c[0], cam.eye[1] - c[1], cam.eye[2] - c[2]];
    let draw_wire = viz == AdaptiveVizMode::VoxelFarField && (max_x - min_x) >= 4.0;
    let wire_col = if brick.is_foliage {
        rgb(112, 236, 134)
    } else {
        rgb(118, 204, 248)
    };

    for &(verts, face_n, face_idx) in &FACES {
        let face_n = instance.map_or(face_n, |inst| world_normal(inst, face_n));
        if dot_arr(face_n, to_eye) <= world_radius * 0.5 {
            continue;
        }
        let (Some(p0), Some(p1), Some(p2), Some(p3)) = (
            proj[verts[0]],
            proj[verts[1]],
            proj[verts[2]],
            proj[verts[3]],
        ) else {
            continue;
        };

        if !wire_only {
            let fcol = voxel_face_color(brick, brick_idx, face_idx, face_n, viz, gi_grid, sun_dir);
            fb.fill_triangle_z_clipped(p0, p1, p2, fcol, fcol, fcol, clip);
            fb.fill_triangle_z_clipped(p0, p2, p3, fcol, fcol, fcol, clip);
        }

        if draw_wire {
            let pts = [p0, p1, p2, p3];
            for e in 0..4 {
                let a = pts[e];
                let b = pts[(e + 1) % 4];
                fb.draw_line_clipped(
                    a.0 as i32, a.1 as i32, b.0 as i32, b.1 as i32, wire_col, clip,
                );
            }
        }
    }
}

fn voxel_face_color(
    brick: &VoxelBrickLod,
    brick_idx: usize,
    face_idx: usize,
    face_n: [f32; 3],
    viz: AdaptiveVizMode,
    gi_grid: &VoxelGiGrid,
    sun_dir: [f32; 3],
) -> [f32; 3] {
    let ndotl = dot_arr(face_n, sun_dir).max(0.14);
    let op_factor = 0.65 + 0.35 * (brick.aniso_opacity[face_idx] as f32 / 255.0);
    match viz {
        AdaptiveVizMode::LitGi => {
            let gi = gi_grid.sample_irradiance(brick.center, face_n);
            let base = if brick.is_foliage {
                [
                    brick.mean_albedo[0] * 0.75 + 0.04,
                    brick.mean_albedo[1] * 0.75 + 0.14,
                    brick.mean_albedo[2] * 0.75 + 0.04,
                ]
            } else {
                brick.mean_albedo
            };
            let sun_rad = [1.15_f32, 1.08, 0.96];
            let mut out = [0.0_f32; 3];
            for k in 0..3 {
                let irr = sun_rad[k] * ndotl + gi[k] * 0.42 + 0.08;
                let lit = base[k] * irr * op_factor;
                out[k] = (lit / (1.0 + 0.35 * lit)).clamp(0.0, 1.0);
            }
            out
        }
        AdaptiveVizMode::ClusterIds => {
            let pal = cluster_palette_color(brick_idx, false, brick.is_foliage);
            let s = (0.52 + 0.48 * ndotl) * op_factor;
            [
                (pal[0] * s).clamp(0.0, 1.0),
                (pal[1] * s).clamp(0.0, 1.0),
                (pal[2] * s).clamp(0.0, 1.0),
            ]
        }
        AdaptiveVizMode::VoxelFarField => {
            let base = if brick.is_foliage {
                // Chlorophyll foliage far-field tint
                [
                    brick.mean_albedo[0] * 0.45 + 0.09,
                    brick.mean_albedo[1] * 0.55 + 0.34,
                    brick.mean_albedo[2] * 0.45 + 0.12,
                ]
            } else {
                [
                    brick.mean_albedo[0] * 0.85 + 0.08,
                    brick.mean_albedo[1] * 0.85 + 0.10,
                    brick.mean_albedo[2] * 0.85 + 0.14,
                ]
            };
            let s = (0.48 + 0.52 * ndotl) * op_factor;
            [
                (base[0] * s).clamp(0.0, 1.0),
                (base[1] * s).clamp(0.0, 1.0),
                (base[2] * s).clamp(0.0, 1.0),
            ]
        }
        AdaptiveVizMode::GiRadiance => {
            let gi = gi_grid.sample_irradiance(brick.center, face_n);
            let boost = 0.75 + 0.25 * face_n[1].max(0.0);
            [
                (gi[0] * boost / (1.0 + gi[0] * boost)).clamp(0.0, 1.0),
                (gi[1] * boost / (1.0 + gi[1] * boost)).clamp(0.0, 1.0),
                (gi[2] * boost / (1.0 + gi[2] * boost)).clamp(0.0, 1.0),
            ]
        }
    }
}

fn scale_color(color: u32, factor: f32) -> u32 {
    let r = (((color >> 16) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u8;
    let g = (((color >> 8) & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u8;
    let b = ((color & 0xFF) as f32 * factor).clamp(0.0, 255.0) as u8;
    rgb(r, g, b)
}

fn push_quad(tris: &mut Vec<Tri3D>, a: Vec3, b: Vec3, c: Vec3, d: Vec3, base: u32, edge: u32) {
    tris.push(Tri3D {
        v: [a, b, c],
        base_color: base,
        edge_color: edge,
    });
    tris.push(Tri3D {
        v: [a, c, d],
        base_color: base,
        edge_color: edge,
    });
}

fn push_box(tris: &mut Vec<Tri3D>, center: Vec3, half: Vec3, base: u32, edge: u32) {
    let x0 = center.x - half.x;
    let x1 = center.x + half.x;
    let y0 = center.y - half.y;
    let y1 = center.y + half.y;
    let z0 = center.z - half.z;
    let z1 = center.z + half.z;

    let p000 = Vec3::new(x0, y0, z0);
    let p100 = Vec3::new(x1, y0, z0);
    let p110 = Vec3::new(x1, y1, z0);
    let p010 = Vec3::new(x0, y1, z0);
    let p001 = Vec3::new(x0, y0, z1);
    let p101 = Vec3::new(x1, y0, z1);
    let p111 = Vec3::new(x1, y1, z1);
    let p011 = Vec3::new(x0, y1, z1);

    push_quad(tris, p001, p101, p111, p011, base, edge); // +Z front
    push_quad(tris, p100, p000, p010, p110, base, edge); // -Z back
    push_quad(tris, p101, p100, p110, p111, base, edge); // +X right
    push_quad(tris, p000, p001, p011, p010, base, edge); // -X left
    push_quad(tris, p011, p111, p110, p010, base, edge); // +Y top
    push_quad(tris, p000, p100, p101, p001, base, edge); // -Y bottom
}

fn push_octahedron(tris: &mut Vec<Tri3D>, center: Vec3, radius: f32, base: u32, edge: u32) {
    let top = Vec3::new(center.x, center.y + radius, center.z);
    let bot = Vec3::new(center.x, center.y - radius, center.z);
    let px = Vec3::new(center.x + radius, center.y, center.z);
    let nx = Vec3::new(center.x - radius, center.y, center.z);
    let pz = Vec3::new(center.x, center.y, center.z + radius);
    let nz = Vec3::new(center.x, center.y, center.z - radius);

    let faces = [
        [pz, px, top],
        [px, nz, top],
        [nz, nx, top],
        [nx, pz, top],
        [px, pz, bot],
        [nz, px, bot],
        [nx, nz, bot],
        [pz, nx, bot],
    ];
    for v in faces {
        tris.push(Tri3D {
            v,
            base_color: base,
            edge_color: edge,
        });
    }
}

fn push_prism(
    tris: &mut Vec<Tri3D>,
    center: Vec3,
    radius: f32,
    half_h: f32,
    sides: usize,
    base: u32,
    edge: u32,
) {
    let top_c = Vec3::new(center.x, center.y + half_h, center.z);
    let bot_c = Vec3::new(center.x, center.y - half_h, center.z);
    for i in 0..sides {
        let a0 = (i as f32 / sides as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / sides as f32) * std::f32::consts::TAU;
        let t0 = Vec3::new(
            center.x + radius * a0.cos(),
            center.y + half_h,
            center.z + radius * a0.sin(),
        );
        let t1 = Vec3::new(
            center.x + radius * a1.cos(),
            center.y + half_h,
            center.z + radius * a1.sin(),
        );
        let b0 = Vec3::new(
            center.x + radius * a0.cos(),
            center.y - half_h,
            center.z + radius * a0.sin(),
        );
        let b1 = Vec3::new(
            center.x + radius * a1.cos(),
            center.y - half_h,
            center.z + radius * a1.sin(),
        );
        push_quad(tris, b0, b1, t1, t0, base, edge);
        tris.push(Tri3D {
            v: [top_c, t1, t0],
            base_color: base,
            edge_color: edge,
        });
        tris.push(Tri3D {
            v: [bot_c, b0, b1],
            base_color: base,
            edge_color: edge,
        });
    }
}

fn build_studio_scene(studio: StudioId, accent: u32, tris: &mut Vec<Tri3D>) {
    let wire = scale_color(accent, 1.15);
    match studio {
        StudioId::Dcc => {
            // Character rig mannequin + turntable pedestal
            push_prism(
                tris,
                Vec3::new(0.0, -1.05, 0.0),
                1.05,
                0.14,
                12,
                rgb(74, 82, 98),
                wire,
            );
            push_box(
                tris,
                Vec3::new(0.0, -0.15, 0.0),
                Vec3::new(0.42, 0.52, 0.24),
                accent,
                rgb(255, 220, 190),
            );
            push_octahedron(
                tris,
                Vec3::new(0.0, 0.85, 0.0),
                0.36,
                rgb(245, 180, 120),
                wire,
            );
            push_box(
                tris,
                Vec3::new(-0.68, 0.02, 0.0),
                Vec3::new(0.14, 0.44, 0.14),
                rgb(210, 110, 56),
                wire,
            );
            push_box(
                tris,
                Vec3::new(0.68, 0.02, 0.0),
                Vec3::new(0.14, 0.44, 0.14),
                rgb(210, 110, 56),
                wire,
            );
            push_box(
                tris,
                Vec3::new(-0.22, -0.78, 0.0),
                Vec3::new(0.14, 0.24, 0.16),
                rgb(168, 92, 52),
                wire,
            );
            push_box(
                tris,
                Vec3::new(0.22, -0.78, 0.0),
                Vec3::new(0.14, 0.24, 0.16),
                rgb(168, 92, 52),
                wire,
            );
        }
        StudioId::ImageTexture => {
            // PBR material shader ball + swatch cards
            push_octahedron(
                tris,
                Vec3::new(0.0, 0.15, 0.0),
                0.92,
                accent,
                rgb(255, 210, 232),
            );
            push_prism(
                tris,
                Vec3::new(0.0, -0.95, 0.0),
                0.72,
                0.12,
                10,
                rgb(92, 74, 112),
                wire,
            );
            push_box(
                tris,
                Vec3::new(-1.25, -0.2, 0.35),
                Vec3::new(0.24, 0.55, 0.05),
                rgb(240, 175, 88),
                wire,
            );
            push_box(
                tris,
                Vec3::new(1.25, -0.2, -0.35),
                Vec3::new(0.24, 0.55, 0.05),
                rgb(88, 196, 240),
                wire,
            );
        }
        StudioId::Cad => {
            // Parametric machined motor-mount bracket
            push_box(
                tris,
                Vec3::new(0.0, -0.75, 0.0),
                Vec3::new(1.25, 0.16, 0.85),
                rgb(118, 152, 192),
                wire,
            );
            push_box(
                tris,
                Vec3::new(-0.62, 0.05, 0.0),
                Vec3::new(0.22, 0.68, 0.65),
                accent,
                rgb(210, 238, 255),
            );
            push_prism(
                tris,
                Vec3::new(0.45, -0.20, 0.0),
                0.45,
                0.42,
                10,
                rgb(92, 134, 178),
                wire,
            );
            push_box(
                tris,
                Vec3::new(0.0, -0.30, -0.45),
                Vec3::new(0.55, 0.32, 0.10),
                rgb(78, 116, 158),
                wire,
            );
        }
        StudioId::Media => {
            // Cinema frame + NLE timeline bars
            push_box(
                tris,
                Vec3::new(0.0, 0.30, 0.0),
                Vec3::new(1.20, 0.68, 0.10),
                accent,
                rgb(242, 224, 255),
            );
            push_box(
                tris,
                Vec3::new(-0.55, -0.62, 0.30),
                Vec3::new(0.55, 0.12, 0.14),
                rgb(230, 108, 142),
                wire,
            );
            push_box(
                tris,
                Vec3::new(0.25, -0.62, 0.30),
                Vec3::new(0.75, 0.12, 0.14),
                rgb(96, 188, 240),
                wire,
            );
            push_box(
                tris,
                Vec3::new(0.0, -0.92, 0.30),
                Vec3::new(1.15, 0.10, 0.14),
                rgb(110, 214, 158),
                wire,
            );
        }
        StudioId::Audio => {
            // 7-band 3D spectrum analyzer + studio monitor
            let heights = [0.35, 0.65, 0.95, 0.78, 1.05, 0.58, 0.42];
            for (i, &h) in heights.iter().enumerate() {
                let x = (i as f32 - 3.0) * 0.38;
                let col = if i % 2 == 0 {
                    accent
                } else {
                    rgb(98, 224, 238)
                };
                push_box(
                    tris,
                    Vec3::new(x, -0.95 + h, 0.0),
                    Vec3::new(0.13, h, 0.18),
                    col,
                    rgb(225, 255, 245),
                );
            }
            push_box(
                tris,
                Vec3::new(0.0, -1.06, 0.0),
                Vec3::new(1.45, 0.10, 0.45),
                rgb(54, 68, 82),
                wire,
            );
        }
        // The FEM viewport draws the solved surface directly.
        StudioId::SimAnalysis => {}
        StudioId::DevSelfHost => {
            // Core hub + orbiting group module nodes
            push_octahedron(
                tris,
                Vec3::new(0.0, 0.0, 0.0),
                0.52,
                accent,
                rgb(220, 255, 224),
            );
            for i in 0..6 {
                let a = (i as f32 / 6.0) * std::f32::consts::TAU;
                let x = a.cos() * 1.15;
                let z = a.sin() * 1.15;
                let y = ((i % 2) as f32 - 0.5) * 0.55;
                push_box(
                    tris,
                    Vec3::new(x, y, z),
                    Vec3::new(0.20, 0.20, 0.20),
                    rgb(78, 168, 224),
                    wire,
                );
            }
        }
        StudioId::Eda => {
            // 4-layer PCB board with QFP IC, header pins, and capacitors
            push_box(
                tris,
                Vec3::new(0.0, -0.35, 0.0),
                Vec3::new(1.35, 0.08, 0.92),
                rgb(24, 108, 78),
                wire,
            );
            push_box(
                tris,
                Vec3::new(0.0, -0.16, 0.0),
                Vec3::new(0.42, 0.11, 0.42),
                rgb(38, 44, 54),
                accent,
            );
            push_prism(
                tris,
                Vec3::new(-0.82, -0.05, -0.38),
                0.16,
                0.22,
                8,
                accent,
                rgb(210, 252, 255),
            );
            push_prism(
                tris,
                Vec3::new(-0.82, -0.05, 0.38),
                0.16,
                0.22,
                8,
                accent,
                rgb(210, 252, 255),
            );
            for i in 0..4 {
                push_box(
                    tris,
                    Vec3::new(0.86, -0.16, -0.45 + i as f32 * 0.30),
                    Vec3::new(0.10, 0.12, 0.07),
                    rgb(228, 188, 68),
                    wire,
                );
            }
        }
        StudioId::Geo => {
            // 3D stepped DEM elevation terrain mesh
            let grid_n = 5_usize;
            let step = 0.44_f32;
            let origin = -((grid_n as f32) * step) * 0.5;
            let elev = |gx: usize, gz: usize| -> f32 {
                let dx = gx as f32 - 2.2;
                let dz = gz as f32 - 2.2;
                let peak = (-(dx * dx + dz * dz) * 0.28).exp() * 1.15;
                -0.65 + peak + ((gx as f32 * 0.9).sin() * 0.12)
            };
            for gz in 0..grid_n {
                for gx in 0..grid_n {
                    let x0 = origin + gx as f32 * step;
                    let x1 = x0 + step;
                    let z0 = origin + gz as f32 * step;
                    let z1 = z0 + step;
                    let p00 = Vec3::new(x0, elev(gx, gz), z0);
                    let p10 = Vec3::new(x1, elev(gx + 1, gz), z0);
                    let p11 = Vec3::new(x1, elev(gx + 1, gz + 1), z1);
                    let p01 = Vec3::new(x0, elev(gx, gz + 1), z1);
                    let avg_h = (p00.y + p10.y + p11.y + p01.y) * 0.25;
                    let col = if avg_h > 0.15 {
                        rgb(218, 224, 210)
                    } else if avg_h > -0.20 {
                        accent
                    } else {
                        rgb(58, 128, 168)
                    };
                    push_quad(tris, p00, p01, p11, p10, col, rgb(220, 245, 195));
                }
            }
        }
    }
}
