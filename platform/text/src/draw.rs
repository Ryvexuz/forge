use std::collections::HashMap;

use crate::font::{FontFace, OutlineCmd};
use crate::image::{CoverageBuffer, RgbaImage};
use crate::layout::TextLayout;
use crate::raster::{RasterCmd, rasterize_coverage};

#[derive(Debug, Clone)]
struct CachedGlyphBitmap {
    x_offset: isize,
    y_offset: isize,
    width: usize,
    height: usize,
    cov: Vec<u8>,
}

/// Bounded cache of rasterized glyph coverage bitmaps keyed by `(font_id, glyph_id, size_tenths_px)`.
#[derive(Debug)]
pub struct GlyphCache {
    entries: HashMap<(usize, u16, u32), CachedGlyphBitmap>,
    capacity: usize,
}

impl GlyphCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::with_capacity(capacity.min(4096)),
            capacity: capacity.max(64),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Blends every glyph in `layout` into a top-down `0xAARRGGBB` pixel buffer clipped to
    /// `[x0, y0, x1, y1]` using this persistent glyph bitmap cache.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_layout_into_bgra_u32(
        &mut self,
        layout: &TextLayout,
        fonts: &[FontFace],
        origin_x: f32,
        origin_y: f32,
        pixels: &mut [u32],
        fb_width: usize,
        fb_height: usize,
        clip: [i32; 4],
    ) {
        if fb_width == 0 || fb_height == 0 || pixels.len() < fb_width.saturating_mul(fb_height) {
            return;
        }
        let cx0 = clip[0].max(0) as isize;
        let cy0 = clip[1].max(0) as isize;
        let cx1 = clip[2].min(fb_width as i32) as isize;
        let cy1 = clip[3].min(fb_height as i32) as isize;
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }

        for line in &layout.lines {
            let base_y = origin_y + line.baseline_y;
            for run in &line.runs {
                let Some(font) = fonts.get(run.font_id) else {
                    continue;
                };
                let [sr, sg, sb, sa] = run.color;
                if sa == 0 {
                    continue;
                }
                let sr = u32::from(sr);
                let sg = u32::from(sg);
                let sb = u32::from(sb);
                let sa = u32::from(sa);
                let solid = 0xFF00_0000 | (sr << 16) | (sg << 8) | sb;
                let size_key = (run.font_size_px * 10.0).round().max(1.0) as u32;

                for glyph in &run.glyphs {
                    let gx = (origin_x + glyph.x).round() as isize;
                    let gy = (base_y + glyph.y).round() as isize;
                    // The baseline and pen origin can be outside the clip while
                    // an ascender or a mark with a negative left bearing is in it.
                    // Intersect the bitmap after applying its actual offsets.
                    let bmp = self.get_or_rasterize_keyed(
                        run.font_id,
                        glyph.glyph_id,
                        size_key,
                        run.font_size_px,
                        font,
                    );
                    if bmp.width == 0 || bmp.height == 0 {
                        continue;
                    }
                    let dx = gx.saturating_add(bmp.x_offset);
                    let dy = gy.saturating_add(bmp.y_offset);
                    let sy_start = cy0.saturating_sub(dy).max(0) as usize;
                    let sy_end = cy1.saturating_sub(dy).clamp(0, bmp.height as isize) as usize;
                    let sx_start = cx0.saturating_sub(dx).max(0) as usize;
                    let sx_end = cx1.saturating_sub(dx).clamp(0, bmp.width as isize) as usize;
                    if sy_start >= sy_end || sx_start >= sx_end {
                        continue;
                    }
                    let span = sx_end - sx_start;
                    let px_start = (dx + sx_start as isize) as usize;
                    if sa == 255 {
                        for sy in sy_start..sy_end {
                            let py = (dy + sy as isize) as usize;
                            let dst_row = &mut pixels[py * fb_width + px_start..][..span];
                            let src_row = &bmp.cov[sy * bmp.width + sx_start..][..span];
                            for (dst_px, &cov) in dst_row.iter_mut().zip(src_row) {
                                if cov == 0 {
                                    continue;
                                }
                                if cov == 255 {
                                    *dst_px = solid;
                                } else {
                                    let alpha = u32::from(cov);
                                    let inv = 255 - alpha;
                                    let dst = *dst_px;
                                    let dr = (dst >> 16) & 0xFF;
                                    let dg = (dst >> 8) & 0xFF;
                                    let db = dst & 0xFF;
                                    let r = (sr * alpha + dr * inv + 127) / 255;
                                    let g = (sg * alpha + dg * inv + 127) / 255;
                                    let b = (sb * alpha + db * inv + 127) / 255;
                                    *dst_px = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                                }
                            }
                        }
                    } else {
                        for sy in sy_start..sy_end {
                            let py = (dy + sy as isize) as usize;
                            let dst_row = &mut pixels[py * fb_width + px_start..][..span];
                            let src_row = &bmp.cov[sy * bmp.width + sx_start..][..span];
                            for (dst_px, &cov) in dst_row.iter_mut().zip(src_row) {
                                if cov == 0 {
                                    continue;
                                }
                                let alpha = (u32::from(cov) * sa + 127) / 255;
                                if alpha == 0 {
                                    continue;
                                }
                                if alpha >= 255 {
                                    *dst_px = solid;
                                } else {
                                    let dst = *dst_px;
                                    let inv = 255 - alpha;
                                    let dr = (dst >> 16) & 0xFF;
                                    let dg = (dst >> 8) & 0xFF;
                                    let db = dst & 0xFF;
                                    let r = (sr * alpha + dr * inv + 127) / 255;
                                    let g = (sg * alpha + dg * inv + 127) / 255;
                                    let b = (sb * alpha + db * inv + 127) / 255;
                                    *dst_px = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn get_or_rasterize(
        &mut self,
        font_id: usize,
        glyph_id: u16,
        font_size_px: f32,
        font: &FontFace,
    ) -> Option<&CachedGlyphBitmap> {
        let size_key = (font_size_px * 10.0).round().max(1.0) as u32;
        Some(self.get_or_rasterize_keyed(font_id, glyph_id, size_key, font_size_px, font))
    }

    #[inline]
    fn get_or_rasterize_keyed(
        &mut self,
        font_id: usize,
        glyph_id: u16,
        size_key: u32,
        font_size_px: f32,
        font: &FontFace,
    ) -> &CachedGlyphBitmap {
        let key = (font_id, glyph_id, size_key);
        if self.entries.len() >= self.capacity && !self.entries.contains_key(&key) {
            self.entries.clear();
        }
        self.entries
            .entry(key)
            .or_insert_with(|| rasterize_font_glyph(font, glyph_id, font_size_px))
    }
}

fn rasterize_font_glyph(font: &FontFace, glyph_id: u16, font_size_px: f32) -> CachedGlyphBitmap {
    let Some(cmds) = font.outline_glyph(glyph_id) else {
        return CachedGlyphBitmap {
            x_offset: 0,
            y_offset: 0,
            width: 0,
            height: 0,
            cov: Vec::new(),
        };
    };
    if cmds.is_empty() {
        return CachedGlyphBitmap {
            x_offset: 0,
            y_offset: 0,
            width: 0,
            height: 0,
            cov: Vec::new(),
        };
    }

    let scale = font_size_px / (font.units_per_em() as f32);
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    let mut update_bounds = |x: f32, y: f32| {
        let px = x * scale;
        let py = -y * scale;
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    };

    for &cmd in &cmds {
        match cmd {
            OutlineCmd::MoveTo(x, y) | OutlineCmd::LineTo(x, y) => update_bounds(x, y),
            OutlineCmd::QuadTo(x1, y1, x, y) => {
                update_bounds(x1, y1);
                update_bounds(x, y);
            }
            OutlineCmd::CubicTo(x1, y1, x2, y2, x, y) => {
                update_bounds(x1, y1);
                update_bounds(x2, y2);
                update_bounds(x, y);
            }
            OutlineCmd::Close => {}
        }
    }

    if !min_x.is_finite() || max_x <= min_x || max_y <= min_y {
        return CachedGlyphBitmap {
            x_offset: 0,
            y_offset: 0,
            width: 0,
            height: 0,
            cov: Vec::new(),
        };
    }

    let x0 = (min_x.floor() as isize) - 1;
    let y0 = (min_y.floor() as isize) - 1;
    let x1 = (max_x.ceil() as isize) + 1;
    let y1 = (max_y.ceil() as isize) + 1;
    let width = (x1 - x0).max(1) as usize;
    let height = (y1 - y0).max(1) as usize;
    let ox = x0 as f32;
    let oy = y0 as f32;

    let raster_cmds: Vec<RasterCmd> = cmds
        .into_iter()
        .map(|cmd| match cmd {
            OutlineCmd::MoveTo(x, y) => RasterCmd::MoveTo(x * scale - ox, -y * scale - oy),
            OutlineCmd::LineTo(x, y) => RasterCmd::LineTo(x * scale - ox, -y * scale - oy),
            OutlineCmd::QuadTo(x1, y1, x, y) => RasterCmd::QuadTo(
                x1 * scale - ox,
                -y1 * scale - oy,
                x * scale - ox,
                -y * scale - oy,
            ),
            OutlineCmd::CubicTo(x1, y1, x2, y2, x, y) => RasterCmd::CubicTo(
                x1 * scale - ox,
                -y1 * scale - oy,
                x2 * scale - ox,
                -y2 * scale - oy,
                x * scale - ox,
                -y * scale - oy,
            ),
            OutlineCmd::Close => RasterCmd::Close,
        })
        .collect();

    let cov = rasterize_coverage(&raster_cmds, width, height);
    CachedGlyphBitmap {
        x_offset: x0,
        y_offset: y0,
        width,
        height,
        cov,
    }
}

/// Renders a `TextLayout` onto an `RgbaImage` with padding and background color.
pub fn render_layout_to_rgba(
    layout: &TextLayout,
    fonts: &[FontFace],
    padding: usize,
    bg_rgba: [u8; 4],
) -> RgbaImage {
    let w = (layout.width.ceil() as usize).max(1) + padding * 2;
    let h = (layout.height.ceil() as usize).max(1) + padding * 2;
    let mut img = RgbaImage::filled(w, h, bg_rgba);
    let mut cache = GlyphCache::new(1024);

    for line in &layout.lines {
        let base_y = (padding as f32) + line.baseline_y;
        for run in &line.runs {
            let Some(font) = fonts.get(run.font_id) else {
                continue;
            };
            for glyph in &run.glyphs {
                let gx = ((padding as f32) + glyph.x).round() as isize;
                let gy = (base_y + glyph.y).round() as isize;
                if let Some(bmp) =
                    cache.get_or_rasterize(run.font_id, glyph.glyph_id, run.font_size_px, font)
                    && bmp.width > 0
                    && bmp.height > 0
                {
                    img.blend_coverage(
                        gx + bmp.x_offset,
                        gy + bmp.y_offset,
                        bmp.width,
                        bmp.height,
                        &bmp.cov,
                        run.color,
                    );
                }
            }
        }
    }

    img
}

/// Rasterizes a laid-out line directly into a `CoverageBuffer` using `GlyphCache`.
pub fn draw_layout_into_coverage(
    layout: &TextLayout,
    fonts: &[FontFace],
    origin_x: f32,
    origin_y: f32,
    buf: &mut CoverageBuffer,
    cache: &mut GlyphCache,
) {
    let bw = buf.width;
    let bh = buf.height;
    let bw_i = bw as isize;
    let bh_i = bh as isize;
    for line in &layout.lines {
        let base_y = origin_y + line.baseline_y;
        for run in &line.runs {
            let Some(font) = fonts.get(run.font_id) else {
                continue;
            };
            let size_key = (run.font_size_px * 10.0).round().max(1.0) as u32;
            for glyph in &run.glyphs {
                let gx = (origin_x + glyph.x).round() as isize;
                let gy = (base_y + glyph.y).round() as isize;
                if gx >= bw_i || gy >= bh_i {
                    continue;
                }
                let bmp = cache.get_or_rasterize_keyed(
                    run.font_id,
                    glyph.glyph_id,
                    size_key,
                    run.font_size_px,
                    font,
                );
                if bmp.width == 0 || bmp.height == 0 {
                    continue;
                }
                let dx = gx + bmp.x_offset;
                let dy = gy + bmp.y_offset;
                let sy_start = (-dy).max(0) as usize;
                let sy_end = (bh_i - dy).clamp(0, bmp.height as isize) as usize;
                let sx_start = (-dx).max(0) as usize;
                let sx_end = (bw_i - dx).clamp(0, bmp.width as isize) as usize;
                if sy_start >= sy_end || sx_start >= sx_end {
                    continue;
                }
                let span = sx_end - sx_start;
                let px_start = (dx + sx_start as isize) as usize;
                for sy in sy_start..sy_end {
                    let py = (dy + sy as isize) as usize;
                    let dst_row = &mut buf.data[py * bw + px_start..][..span];
                    let src_row = &bmp.cov[sy * bmp.width + sx_start..][..span];
                    for (dst, &c) in dst_row.iter_mut().zip(src_row) {
                        *dst = dst.saturating_add(c);
                    }
                }
            }
        }
    }
}
