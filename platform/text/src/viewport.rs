use std::collections::{HashMap, VecDeque};

use crate::doc::Document;
use crate::draw::{GlyphCache, draw_layout_into_coverage};
use crate::error::TextError;
use crate::font::FontFace;
use crate::image::CoverageBuffer;
use crate::layout::{LayoutOptions, TextLayout, layout_text};

/// Statistics reported for a single rendered viewport frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStats {
    pub visible_lines: usize,
    pub lines_shaped_now: usize,
    pub cache_hits: usize,
}

/// Virtualized viewport over a `Document` that shapes and rasterizes ONLY visible lines.
#[derive(Debug)]
pub struct Viewport {
    pub window_lines: usize,
    pub scroll_top: usize,
    pub font_size_px: f32,
    pub line_height_px: f32,
    pub cache_capacity: usize,
    line_cache: HashMap<usize, TextLayout>,
    cache_order: VecDeque<usize>,
    glyph_cache: GlyphCache,
    pub total_lines_shaped: usize,
    pub shaped_max_per_frame: usize,
}

impl Viewport {
    pub fn new(window_lines: usize, font_size_px: f32) -> Self {
        let cap = (window_lines * 2).max(128);
        Self {
            window_lines,
            scroll_top: 0,
            font_size_px,
            line_height_px: (font_size_px * 1.25).ceil(),
            cache_capacity: cap,
            line_cache: HashMap::with_capacity(cap),
            cache_order: VecDeque::with_capacity(cap),
            glyph_cache: GlyphCache::new(2048),
            total_lines_shaped: 0,
            shaped_max_per_frame: 0,
        }
    }

    pub fn cached_line_count(&self) -> usize {
        self.line_cache.len()
    }

    /// Returns the `(doc_line_idx, text_slice)` pairs currently visible at `scroll_top`.
    /// When `fault_skip_line` is true (planted fault test), skips 1 line in every 1000 lines.
    pub fn visible_lines<'a>(
        &self,
        doc: &'a Document,
        scroll_top: usize,
        fault_skip_line: bool,
    ) -> Vec<(usize, &'a str)> {
        let total = doc.line_count();
        if total == 0 || self.window_lines == 0 {
            return Vec::new();
        }
        let max_top = total.saturating_sub(self.window_lines);
        let top = scroll_top.min(max_top);
        let end = (top + self.window_lines).min(total);
        let mut out = Vec::with_capacity(end - top);
        for row in top..end {
            let effective_idx = if fault_skip_line && row >= 1000 && row % 1000 == 0 {
                (row + 1).min(total - 1)
            } else {
                row
            };
            if let Some(s) = doc.line_str(effective_idx) {
                out.push((row, s));
            }
        }
        out
    }

    /// Shapes visible lines (using bounded cache) and rasterizes them into `buf`.
    pub fn render_frame(
        &mut self,
        doc: &Document,
        fonts: &[FontFace],
        scroll_top: usize,
        buf: &mut CoverageBuffer,
        fault_skip_line: bool,
    ) -> Result<FrameStats, TextError> {
        self.scroll_top = scroll_top;
        buf.clear();

        let visible = self.visible_lines(doc, scroll_top, fault_skip_line);
        let mut shaped_now = 0usize;
        let mut cache_hits = 0usize;

        let options = LayoutOptions {
            max_width: f32::INFINITY,
            default_font_size_px: self.font_size_px,
            ..LayoutOptions::default()
        };

        for (slot_idx, &(doc_idx, line_str)) in visible.iter().enumerate() {
            let layout_ref = if self.line_cache.contains_key(&doc_idx) {
                cache_hits += 1;
                self.line_cache.get(&doc_idx).expect("checked")
            } else {
                let laid = layout_text(line_str, &[], fonts, &options)?;
                if self.line_cache.len() >= self.cache_capacity {
                    if let Some(old_key) = self.cache_order.pop_front() {
                        self.line_cache.remove(&old_key);
                    }
                }
                self.line_cache.insert(doc_idx, laid);
                self.cache_order.push_back(doc_idx);
                shaped_now += 1;
                self.total_lines_shaped += 1;
                self.line_cache.get(&doc_idx).expect("just inserted")
            };

            let origin_y = (slot_idx as f32) * self.line_height_px;
            draw_layout_into_coverage(layout_ref, fonts, 8.0, origin_y, buf, &mut self.glyph_cache);
        }

        if shaped_now > self.shaped_max_per_frame {
            self.shaped_max_per_frame = shaped_now;
        }

        Ok(FrameStats {
            visible_lines: visible.len(),
            lines_shaped_now: shaped_now,
            cache_hits,
        })
    }
}
