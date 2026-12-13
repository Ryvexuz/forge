//! Unified UI layout (`editor-shell`), vector rasterization (`vector2d`), and
//! shaped typography (`text`) compositor for `desktop-studio`.

use std::collections::HashMap;

use editor_shell::dock::{DockNode, DockTree, PanelId, PanelSlot, RATIO_SCALE, Rect, SplitDir};
use editor_shell::theme::Theme;
use text::draw::GlyphCache;
use text::font::FontFace;
use text::layout::{LayoutOptions, StyleSpan, TextLayout, layout_text};
use vector2d::flatten::flatten;
use vector2d::geom::Matrix;
use vector2d::image::Mask;
use vector2d::paint::{Color, Paint};
use vector2d::path::{FillRule, Path};
use vector2d::raster::fill;
use vector2d::stroke::{LineCap, LineJoin, StrokeStyle, stroke};

// Studio Grid uses the project’s Timeline 5×7 alphabet with ASCII punctuation.
// The shaping fixtures intentionally use placeholder outlines for most letters.
const LATIN_REGULAR_TTF: &[u8] = include_bytes!("../assets/studio.ttf");
const LATIN_BOLD_TTF: &[u8] = include_bytes!("../assets/studio-bold.ttf");

/// Non-overlapping studio workspace rectangles computed via `editor_shell::dock::DockTree`.
#[derive(Clone, Debug)]
pub struct StudioDockLayout {
    pub tree: DockTree,
    pub theme: Theme,
    pub top_bar: Rect,
    pub inspector: Rect,
    pub inspector_header: Rect,
    pub inspector_mode_panel: Rect,
    pub inspector_context: Rect,
    pub inspector_telemetry: Rect,
    pub viewport: Rect,
    pub bottom_legend: Rect,
    pub panel_rects: Vec<(PanelId, Rect)>,
}

impl StudioDockLayout {
    pub fn compute(width: i32, height: i32) -> Self {
        let top_id = PanelId(1);
        let insp_hdr_id = PanelId(2);
        let insp_mode_id = PanelId(3);
        let insp_ctx_id = PanelId(4);
        let insp_tel_id = PanelId(5);
        let vp_id = PanelId(6);
        let legend_id = PanelId(7);

        let inspector_node = DockNode::Split {
            dir: SplitDir::Vertical,
            ratios: vec![7189, 24315, 7824, RATIO_SCALE - 7189 - 24315 - 7824],
            children: vec![
                DockNode::Panel(PanelSlot {
                    id: insp_hdr_id,
                    kind: "studio.inspector.header".to_owned(),
                    state: Vec::new(),
                }),
                DockNode::Panel(PanelSlot {
                    id: insp_mode_id,
                    kind: "studio.inspector.mode_panel".to_owned(),
                    state: Vec::new(),
                }),
                DockNode::Panel(PanelSlot {
                    id: insp_ctx_id,
                    kind: "studio.inspector.core_context".to_owned(),
                    state: Vec::new(),
                }),
                DockNode::Panel(PanelSlot {
                    id: insp_tel_id,
                    kind: "studio.inspector.telemetry".to_owned(),
                    state: Vec::new(),
                }),
            ],
        };

        let body_node = DockNode::Split {
            dir: SplitDir::Horizontal,
            ratios: vec![17204, RATIO_SCALE - 17204],
            children: vec![
                inspector_node,
                DockNode::Panel(PanelSlot {
                    id: vp_id,
                    kind: "studio.viewport_3d".to_owned(),
                    state: Vec::new(),
                }),
            ],
        };

        let root = DockNode::Split {
            dir: SplitDir::Vertical,
            ratios: vec![4734, 56434, RATIO_SCALE - 4734 - 56434],
            children: vec![
                DockNode::Panel(PanelSlot {
                    id: top_id,
                    kind: "studio.top_bar".to_owned(),
                    state: Vec::new(),
                }),
                body_node,
                DockNode::Panel(PanelSlot {
                    id: legend_id,
                    kind: "studio.timeline_legend".to_owned(),
                    state: Vec::new(),
                }),
            ],
        };

        let tree = DockTree::from_root(root).expect("valid studio DockTree");
        let panel_rects = tree.rects(width, height).expect("studio DockTree rects");

        let find = |pid: PanelId| -> Rect {
            panel_rects
                .iter()
                .find(|(id, _)| *id == pid)
                .map(|(_, r)| *r)
                .expect("panel id present in DockTree")
        };

        let inspector_header = find(insp_hdr_id);
        let inspector_mode_panel = find(insp_mode_id);
        let inspector_context = find(insp_ctx_id);
        let inspector_telemetry = find(insp_tel_id);
        let inspector = Rect {
            x: inspector_header.x,
            y: inspector_header.y,
            w: inspector_header.w,
            h: inspector_header.h
                + inspector_mode_panel.h
                + inspector_context.h
                + inspector_telemetry.h,
        };

        let theme = Theme {
            bg: 0x0f1218ff,
            panel_bg: 0x161b25ff,
            header_bg: 0x161a24ff,
            border: 0x2c3446ff,
            text: 0xeef2faff,
            text_muted: 0x9eb0c8ff,
            ..Theme::default()
        };

        Self {
            tree,
            theme,
            top_bar: find(top_id),
            inspector,
            inspector_header,
            inspector_mode_panel,
            inspector_context,
            inspector_telemetry,
            viewport: find(vp_id),
            bottom_legend: find(legend_id),
            panel_rects,
        }
    }

    #[must_use]
    pub fn has_zero_overlap(&self) -> bool {
        for (i, &(_, a)) in self.panel_rects.iter().enumerate() {
            if a.w <= 0 || a.h <= 0 {
                return false;
            }
            for &(_, b) in self.panel_rects.iter().skip(i + 1) {
                let overlap_x = a.x < b.x + b.w && b.x < a.x + a.w;
                let overlap_y = a.y < b.y + b.h && b.y < a.y + a.h;
                if overlap_x && overlap_y {
                    return false;
                }
            }
        }
        true
    }
}

/// Persistent `platform/text` shaper + glyph coverage cache.
pub struct StudioTextEngine {
    fonts: Vec<FontFace>,
    glyph_cache: GlyphCache,
    layout_cache: HashMap<(String, u32, bool), TextLayout>,
}

impl StudioTextEngine {
    pub fn new() -> Self {
        let regular = FontFace::from_bytes(LATIN_REGULAR_TTF.to_vec(), 0)
            .expect("embedded studio.ttf is valid SFNT");
        let bold = FontFace::from_bytes(LATIN_BOLD_TTF.to_vec(), 0)
            .expect("embedded studio-bold.ttf is valid SFNT");
        Self {
            fonts: vec![regular, bold],
            glyph_cache: GlyphCache::new(1024),
            layout_cache: HashMap::with_capacity(256),
        }
    }

    #[inline]
    const fn scale_to_px_and_bold(scale: i32) -> (f32, bool) {
        if scale <= 1 {
            (11.0, false)
        } else {
            ((scale as f32) * 9.0, true)
        }
    }

    fn get_or_layout(&mut self, text: &str, font_size_px: f32, bold: bool) -> TextLayout {
        let size_key = (font_size_px * 10.0).round() as u32;
        if let Some(cached) = self
            .layout_cache
            .get(&(text.to_owned(), size_key, bold))
        {
            return cached.clone();
        }
        if self.layout_cache.len() >= 1024 {
            self.layout_cache.clear();
        }
        let font_id = if bold { 1 } else { 0 };
        let span = StyleSpan {
            byte_start: 0,
            byte_end: text.len(),
            font_id: Some(font_id),
            font_size_px,
            weight: if bold { 700 } else { 400 },
            italic: false,
            color: [255, 255, 255, 255],
        };
        let opts = LayoutOptions {
            max_width: f32::INFINITY,
            default_font_size_px: font_size_px,
            default_color: [255, 255, 255, 255],
            base_level: None,
            features: Vec::new(),
            disable_bidi: false,
        };
        let layout = layout_text(text, &[span], &self.fonts, &opts).unwrap_or(TextLayout {
            width: 0.0,
            height: font_size_px,
            lines: Vec::new(),
        });
        self.layout_cache
            .insert((text.to_owned(), size_key, bold), layout.clone());
        layout
    }

    pub fn measure_width(&mut self, text: &str, scale: i32) -> i32 {
        if text.is_empty() {
            return 0;
        }
        let (px, bold) = Self::scale_to_px_and_bold(scale);
        let layout = self.get_or_layout(text, px, bold);
        layout.width.ceil() as i32
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        pixels: &mut [u32],
        fb_w: usize,
        fb_h: usize,
        x: i32,
        y: i32,
        scale: i32,
        text_str: &str,
        color_u32: u32,
        clip: [i32; 4],
    ) {
        if text_str.is_empty() {
            return;
        }
        let (px, bold) = Self::scale_to_px_and_bold(scale);
        let mut layout = self.get_or_layout(text_str, px, bold);
        let rgba = u32_bgra_to_rgba8(color_u32);
        for line in &mut layout.lines {
            for run in &mut line.runs {
                run.color = rgba;
            }
        }
        let y_adjust = if scale <= 1 { -1.0 } else { -2.0 };
        self.glyph_cache.draw_layout_into_bgra_u32(
            &layout,
            &self.fonts,
            x as f32,
            y as f32 + y_adjust,
            pixels,
            fb_w,
            fb_h,
            clip,
        );
    }
}

impl Default for StudioTextEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum MaskKind {
    FillRect,
    FillRounded,
    StrokeRounded,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MaskKey {
    kind: MaskKind,
    w: u32,
    h: u32,
    radius_tenths: u32,
    stroke_tenths: u32,
}

/// Persistent `platform/vector2d` path, stroke, paint, and analytic rasterizer engine.
pub struct StudioVectorEngine {
    mask_cache: HashMap<MaskKey, Mask>,
}

impl StudioVectorEngine {
    pub fn new() -> Self {
        Self {
            mask_cache: HashMap::with_capacity(256),
        }
    }

    fn get_or_build_mask(&mut self, key: MaskKey) -> &Mask {
        if !self.mask_cache.contains_key(&key) {
            if self.mask_cache.len() >= 512 {
                self.mask_cache.clear();
            }
            let w = key.w as f32;
            let h = key.h as f32;
            let r = key.radius_tenths as f32 / 10.0;
            let sw = key.stroke_tenths as f32 / 10.0;
            let mask = match key.kind {
                MaskKind::FillRect => {
                    let path = rect_path(0.0, 0.0, w, h);
                    let polys = flatten(&path, Matrix::IDENTITY, 0.25).unwrap_or_default();
                    fill(&polys, FillRule::NonZero, key.w, key.h)
                }
                MaskKind::FillRounded => {
                    let path = rounded_rect_path(0.0, 0.0, w, h, r);
                    let polys = flatten(&path, Matrix::IDENTITY, 0.15).unwrap_or_default();
                    fill(&polys, FillRule::NonZero, key.w, key.h)
                }
                MaskKind::StrokeRounded => {
                    let inset = (sw * 0.5).min(w * 0.25).min(h * 0.25);
                    let path = rounded_rect_path(
                        inset,
                        inset,
                        (w - sw).max(1.0),
                        (h - sw).max(1.0),
                        (r - inset).max(0.0),
                    );
                    let user_polys = flatten(&path, Matrix::IDENTITY, 0.15).unwrap_or_default();
                    let style = StrokeStyle {
                        width: sw,
                        cap: LineCap::Butt,
                        join: LineJoin::Miter,
                        miter_limit: 4.0,
                    };
                    let stroke_polys = stroke(&user_polys, style).unwrap_or_default();
                    fill(&stroke_polys, FillRule::NonZero, key.w, key.h)
                }
            };
            self.mask_cache.insert(key, mask);
        }
        self.mask_cache.get(&key).expect("just inserted")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_rect(
        &mut self,
        pixels: &mut [u32],
        fb_w: usize,
        fb_h: usize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color_u32: u32,
        clip: [i32; 4],
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let paint = Paint::Solid(Color::from_rgba8(
            ((color_u32 >> 16) & 0xFF) as u8,
            ((color_u32 >> 8) & 0xFF) as u8,
            (color_u32 & 0xFF) as u8,
            ((color_u32 >> 24) & 0xFF) as u8,
        ));
        let key = MaskKey {
            kind: MaskKind::FillRect,
            w: w as u32,
            h: h as u32,
            radius_tenths: 0,
            stroke_tenths: 0,
        };
        let mask = self.get_or_build_mask(key);
        composite_mask_bgra_u32(mask, &paint, x, y, pixels, fb_w, fb_h, clip);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        pixels: &mut [u32],
        fb_w: usize,
        fb_h: usize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        radius: i32,
        color_u32: u32,
        clip: [i32; 4],
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let paint = Paint::Solid(Color::from_rgba8(
            ((color_u32 >> 16) & 0xFF) as u8,
            ((color_u32 >> 8) & 0xFF) as u8,
            (color_u32 & 0xFF) as u8,
            ((color_u32 >> 24) & 0xFF) as u8,
        ));
        let r_clamped = radius.clamp(0, w.min(h) / 2) as u32;
        let key = MaskKey {
            kind: if r_clamped == 0 {
                MaskKind::FillRect
            } else {
                MaskKind::FillRounded
            },
            w: w as u32,
            h: h as u32,
            radius_tenths: r_clamped * 10,
            stroke_tenths: 0,
        };
        let mask = self.get_or_build_mask(key);
        composite_mask_bgra_u32(mask, &paint, x, y, pixels, fb_w, fb_h, clip);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        pixels: &mut [u32],
        fb_w: usize,
        fb_h: usize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        radius: i32,
        color_u32: u32,
        clip: [i32; 4],
    ) {
        if w <= 1 || h <= 1 {
            return;
        }
        let paint = Paint::Solid(Color::from_rgba8(
            ((color_u32 >> 16) & 0xFF) as u8,
            ((color_u32 >> 8) & 0xFF) as u8,
            (color_u32 & 0xFF) as u8,
            ((color_u32 >> 24) & 0xFF) as u8,
        ));
        let r_clamped = radius.clamp(0, w.min(h) / 2) as u32;
        let key = MaskKey {
            kind: MaskKind::StrokeRounded,
            w: w as u32,
            h: h as u32,
            radius_tenths: r_clamped * 10,
            stroke_tenths: 12,
        };
        let mask = self.get_or_build_mask(key);
        composite_mask_bgra_u32(mask, &paint, x, y, pixels, fb_w, fb_h, clip);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_path_clipped(
        &self,
        pixels: &mut [u32],
        fb_w: usize,
        fb_h: usize,
        path: &Path,
        stroke_width: f32,
        color_u32: u32,
        bounds: [i32; 4],
        clip: [i32; 4],
    ) {
        let bx0 = bounds[0].max(clip[0]).max(0);
        let by0 = bounds[1].max(clip[1]).max(0);
        let bx1 = bounds[2].min(clip[2]).min(fb_w as i32);
        let by1 = bounds[3].min(clip[3]).min(fb_h as i32);
        if bx0 >= bx1 || by0 >= by1 {
            return;
        }
        let bw = (bx1 - bx0) as u32;
        let bh = (by1 - by0) as u32;
        let xform = Matrix::translate(-(bx0 as f32), -(by0 as f32));
        let Ok(user_polys) = flatten(path, xform, 0.25) else {
            return;
        };
        let style = StrokeStyle {
            width: stroke_width.max(0.75),
            cap: LineCap::Round,
            join: LineJoin::Round,
            miter_limit: 4.0,
        };
        let Ok(stroke_polys) = stroke(&user_polys, style) else {
            return;
        };
        let mask = fill(&stroke_polys, FillRule::NonZero, bw, bh);
        let paint = Paint::Solid(Color::from_rgba8(
            ((color_u32 >> 16) & 0xFF) as u8,
            ((color_u32 >> 8) & 0xFF) as u8,
            (color_u32 & 0xFF) as u8,
            ((color_u32 >> 24) & 0xFF) as u8,
        ));
        composite_mask_bgra_u32(&mask, &paint, bx0, by0, pixels, fb_w, fb_h, clip);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_line_clipped(
        &self,
        pixels: &mut [u32],
        fb_w: usize,
        fb_h: usize,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color_u32: u32,
        clip: [i32; 4],
    ) {
        let mut path = Path::new();
        path.move_to(x0 as f32 + 0.5, y0 as f32 + 0.5);
        path.line_to(x1 as f32 + 0.5, y1 as f32 + 0.5);
        let min_x = x0.min(x1) - 2;
        let min_y = y0.min(y1) - 2;
        let max_x = x0.max(x1) + 3;
        let max_y = y0.max(y1) + 3;
        self.stroke_path_clipped(
            pixels,
            fb_w,
            fb_h,
            &path,
            1.1,
            color_u32,
            [min_x, min_y, max_x, max_y],
            clip,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_polygon_clipped(
        &self,
        pixels: &mut [u32],
        fb_w: usize,
        fb_h: usize,
        pts: &[(f32, f32)],
        closed: bool,
        stroke_width: f32,
        color_u32: u32,
        clip: [i32; 4],
    ) {
        if pts.len() < 2 {
            return;
        }
        let mut path = Path::new();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for (i, &(px, py)) in pts.iter().enumerate() {
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
            if i == 0 {
                path.move_to(px, py);
            } else {
                path.line_to(px, py);
            }
        }
        if closed {
            path.close();
        }
        let pad = stroke_width.ceil() as i32 + 2;
        let bounds = [
            min_x.floor() as i32 - pad,
            min_y.floor() as i32 - pad,
            max_x.ceil() as i32 + pad,
            max_y.ceil() as i32 + pad,
        ];
        self.stroke_path_clipped(
            pixels,
            fb_w,
            fb_h,
            &path,
            stroke_width,
            color_u32,
            bounds,
            clip,
        );
    }
}

impl Default for StudioVectorEngine {
    fn default() -> Self {
        Self::new()
    }
}

fn rect_path(x: f32, y: f32, w: f32, h: f32) -> Path {
    let mut path = Path::new();
    path.move_to(x, y);
    path.line_to(x + w, y);
    path.line_to(x + w, y + h);
    path.line_to(x, y + h);
    path.close();
    path
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Path {
    let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
    if r <= 0.1 {
        return rect_path(x, y, w, h);
    }
    // Cubic Bezier quarter-circle approximation kappa = 0.55228475.
    const KAPPA: f32 = 0.552_284_8;
    let k = r * KAPPA;
    let x0 = x;
    let y0 = y;
    let x1 = x + w;
    let y1 = y + h;

    let mut p = Path::new();
    p.move_to(x0 + r, y0);
    p.line_to(x1 - r, y0);
    p.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
    p.line_to(x1, y1 - r);
    p.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    p.line_to(x0 + r, y1);
    p.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
    p.line_to(x0, y0 + r);
    p.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
    p.close();
    p
}

#[allow(clippy::too_many_arguments)]
fn composite_mask_bgra_u32(
    mask: &Mask,
    paint: &Paint,
    origin_x: i32,
    origin_y: i32,
    pixels: &mut [u32],
    fb_w: usize,
    fb_h: usize,
    clip: [i32; 4],
) {
    let mw = mask.width as i32;
    let mh = mask.height as i32;
    if mw <= 0 || mh <= 0 || fb_w == 0 || fb_h == 0 || pixels.len() < fb_w.saturating_mul(fb_h) {
        return;
    }
    let cx0 = clip[0].max(0).max(origin_x);
    let cy0 = clip[1].max(0).max(origin_y);
    let cx1 = clip[2].min(fb_w as i32).min(origin_x + mw);
    let cy1 = clip[3].min(fb_h as i32).min(origin_y + mh);
    if cx0 >= cx1 || cy0 >= cy1 {
        return;
    }

    if let Paint::Solid(c) = paint {
        let [sr, sg, sb, sa] = c.to_rgba8();
        if sa == 0 {
            return;
        }
        let sr = u32::from(sr);
        let sg = u32::from(sg);
        let sb = u32::from(sb);
        let sa = u32::from(sa);
        let solid_px = 0xFF00_0000 | (sr << 16) | (sg << 8) | sb;

        for py in cy0..cy1 {
            let sy = (py - origin_y) as usize;
            let row_off = (py as usize) * fb_w;
            let mask_row = sy * (mask.width as usize);
            for px in cx0..cx1 {
                let sx = (px - origin_x) as usize;
                let cov = mask.coverage[mask_row + sx];
                if cov <= 0.0 {
                    continue;
                }
                let alpha = ((cov * (sa as f32)).round() as u32).min(255);
                if alpha == 0 {
                    continue;
                }
                let idx = row_off + (px as usize);
                if alpha >= 255 {
                    pixels[idx] = solid_px;
                } else {
                    let dst = pixels[idx];
                    let inv = 255 - alpha;
                    let dr = (dst >> 16) & 0xFF;
                    let dg = (dst >> 8) & 0xFF;
                    let db = dst & 0xFF;
                    let r = (sr * alpha + dr * inv + 127) / 255;
                    let g = (sg * alpha + dg * inv + 127) / 255;
                    let b = (sb * alpha + db * inv + 127) / 255;
                    pixels[idx] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                }
            }
        }
        return;
    }

    for py in cy0..cy1 {
        let sy = (py - origin_y) as usize;
        let row_off = (py as usize) * fb_w;
        let mask_row = sy * (mask.width as usize);
        for px in cx0..cx1 {
            let sx = (px - origin_x) as usize;
            let cov = mask.coverage[mask_row + sx];
            if cov <= 0.0 {
                continue;
            }
            let src = paint.sample_pixel(sx as u32, sy as u32);
            let [sr, sg, sb, sa] = src.to_rgba8();
            let alpha = ((cov * (sa as f32)).round() as u32).min(255);
            if alpha == 0 {
                continue;
            }
            let idx = row_off + (px as usize);
            let sr = u32::from(sr);
            let sg = u32::from(sg);
            let sb = u32::from(sb);
            if alpha >= 255 {
                pixels[idx] = 0xFF00_0000 | (sr << 16) | (sg << 8) | sb;
            } else {
                let dst = pixels[idx];
                let inv = 255 - alpha;
                let dr = (dst >> 16) & 0xFF;
                let dg = (dst >> 8) & 0xFF;
                let db = dst & 0xFF;
                let r = (sr * alpha + dr * inv + 127) / 255;
                let g = (sg * alpha + dg * inv + 127) / 255;
                let b = (sb * alpha + db * inv + 127) / 255;
                pixels[idx] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
            }
        }
    }
}

#[inline]
const fn u32_bgra_to_rgba8(c: u32) -> [u8; 4] {
    [
        ((c >> 16) & 0xFF) as u8,
        ((c >> 8) & 0xFF) as u8,
        (c & 0xFF) as u8,
        ((c >> 24) & 0xFF) as u8,
    ]
}

/// Combined UI compositor owning `editor-shell` dock layout, `text` engine, and `vector2d` engine.
pub struct StudioUiCompositor {
    pub layout: StudioDockLayout,
    pub text: StudioTextEngine,
    pub vector: StudioVectorEngine,
    pub last_ui_composite_ms: f64,
}

impl StudioUiCompositor {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            layout: StudioDockLayout::compute(width as i32, height as i32),
            text: StudioTextEngine::new(),
            vector: StudioVectorEngine::new(),
            last_ui_composite_ms: 0.0,
        }
    }

    pub fn resize(&mut self, width: usize, height: usize) {
        self.layout = StudioDockLayout::compute(width as i32, height as i32);
    }
}
