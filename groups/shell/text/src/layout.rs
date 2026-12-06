use crate::bidi::itemize_runs;
use crate::error::TextError;
use crate::fallback::split_run_by_fallback;
use crate::font::FontFace;
use crate::shape::{FeatureSetting, ScriptTag, TextDirection, shape_run};

/// Rich-text style span over UTF-8 byte range `[byte_start, byte_end)`.
#[derive(Debug, Clone, PartialEq)]
pub struct StyleSpan {
    pub byte_start: usize,
    pub byte_end: usize,
    /// Optional preferred font index in the font list (`None` lets fallback/weight pick).
    pub font_id: Option<usize>,
    pub font_size_px: f32,
    pub weight: u16,
    pub italic: bool,
    pub color: [u8; 4],
}

impl StyleSpan {
    pub fn new(byte_start: usize, byte_end: usize, font_size_px: f32, color: [u8; 4]) -> Self {
        Self {
            byte_start,
            byte_end,
            font_id: None,
            font_size_px,
            weight: 400,
            italic: false,
            color,
        }
    }
}

/// Options controlling paragraph shaping and line wrapping.
#[derive(Debug, Clone)]
pub struct LayoutOptions {
    pub max_width: f32,
    pub default_font_size_px: f32,
    pub default_color: [u8; 4],
    pub base_level: Option<u8>,
    pub features: Vec<FeatureSetting>,
    pub disable_bidi: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            max_width: f32::INFINITY,
            default_font_size_px: 24.0,
            default_color: [20, 20, 20, 255],
            base_level: None,
            features: Vec::new(),
            disable_bidi: false,
        }
    }
}

/// A positioned glyph inside a laid-out `GlyphRun`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutGlyph {
    pub glyph_id: u16,
    pub cluster: u32,
    pub x: f32,
    pub y: f32,
    pub advance_x: f32,
}

/// A homogeneous shaped run on a laid-out line.
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphRun {
    pub font_id: usize,
    pub font_size_px: f32,
    pub color: [u8; 4],
    pub direction: TextDirection,
    pub script: ScriptTag,
    pub glyphs: Vec<LayoutGlyph>,
}

/// A single visual line of laid-out glyph runs.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutLine {
    pub byte_start: usize,
    pub byte_end: usize,
    pub baseline_y: f32,
    pub height: f32,
    pub width: f32,
    pub runs: Vec<GlyphRun>,
}

/// Full laid-out paragraph/document ready for rendering or serialization.
#[derive(Debug, Clone, PartialEq)]
pub struct TextLayout {
    pub width: f32,
    pub height: f32,
    pub lines: Vec<LayoutLine>,
}

/// Computes UAX#14-style line break end byte offsets for a single hard line (no `\n`).
pub fn find_break_opportunities(line: &str) -> Vec<usize> {
    let mut breaks = Vec::new();
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    for i in 0..chars.len() {
        let (idx, ch) = chars[i];
        let end = idx + ch.len_utf8();
        let next_ch = chars.get(i + 1).map(|&(_, c)| c);
        // Break after whitespace (when followed by non-whitespace) or after '-' (when followed by non-space).
        if ch == ' ' || ch == '\t' {
            if next_ch.is_some_and(|nc| nc != ' ' && nc != '\t') {
                breaks.push(end);
            }
        } else if ch == '-' && next_ch.is_some_and(|nc| nc != ' ' && nc != '\t' && nc != '-') {
            breaks.push(end);
        }
    }
    if breaks.last().copied() != Some(line.len()) {
        breaks.push(line.len());
    }
    breaks
}

/// Lays out UTF-8 `text` with optional `spans` across `fonts` using `options`.
pub fn layout_text(
    text: &str,
    spans: &[StyleSpan],
    fonts: &[FontFace],
    options: &LayoutOptions,
) -> Result<TextLayout, TextError> {
    if fonts.is_empty() {
        return Err(TextError::Layout("font list must not be empty".to_string()));
    }
    if !options.default_font_size_px.is_finite() || options.default_font_size_px <= 0.0 {
        return Err(TextError::InvalidArg(
            "default_font_size_px must be finite and positive".to_string(),
        ));
    }

    let normalized_spans = normalize_spans(text, spans, options)?;
    let hard_lines = split_hard_lines(text);

    let mut out_lines = Vec::new();
    let mut cursor_y = 0.0f32;
    let mut max_line_width = 0.0f32;

    for (hl_start, hl_end) in hard_lines {
        let hl_slice = &text[hl_start..hl_end];
        let wrapped_ranges =
            wrap_hard_line(hl_slice, hl_start, &normalized_spans, fonts, options)?;

        for (line_start, line_end) in wrapped_ranges {
            let line_str = &text[line_start..line_end];
            let (runs, line_width, asc, desc, gap) = layout_single_line(
                line_str,
                line_start,
                &normalized_spans,
                fonts,
                options,
            )?;

            let line_height = (asc - desc + gap).max(options.default_font_size_px * 1.2);
            let baseline_y = cursor_y + asc;
            cursor_y += line_height;
            if line_width > max_line_width {
                max_line_width = line_width;
            }

            out_lines.push(LayoutLine {
                byte_start: line_start,
                byte_end: line_end,
                baseline_y,
                height: line_height,
                width: line_width,
                runs,
            });
        }
    }

    Ok(TextLayout {
        width: max_line_width,
        height: cursor_y,
        lines: out_lines,
    })
}

fn split_hard_lines(text: &str) -> Vec<(usize, usize)> {
    if text.is_empty() {
        return vec![(0, 0)];
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            out.push((start, end));
            start = i + 1;
        }
        i += 1;
    }
    out.push((start, text.len()));
    out
}

fn normalize_spans(
    text: &str,
    spans: &[StyleSpan],
    options: &LayoutOptions,
) -> Result<Vec<StyleSpan>, TextError> {
    let text_len = text.len();
    if spans.is_empty() {
        return Ok(vec![StyleSpan {
            byte_start: 0,
            byte_end: text_len,
            font_id: None,
            font_size_px: options.default_font_size_px,
            weight: 400,
            italic: false,
            color: options.default_color,
        }]);
    }
    for sp in spans {
        if sp.byte_start > sp.byte_end
            || sp.byte_end > text_len
            || !text.is_char_boundary(sp.byte_start)
            || !text.is_char_boundary(sp.byte_end)
        {
            return Err(TextError::InvalidArg(format!(
                "span range {}..{} out of bounds or not on UTF-8 char boundaries for text len {text_len}",
                sp.byte_start, sp.byte_end
            )));
        }
        if !sp.font_size_px.is_finite() || sp.font_size_px <= 0.0 {
            return Err(TextError::InvalidArg(
                "span font_size_px must be finite and positive".to_string(),
            ));
        }
    }
    Ok(spans.to_vec())
}

fn span_at(byte_pos: usize, spans: &[StyleSpan], options: &LayoutOptions) -> StyleSpan {
    for sp in spans {
        if byte_pos >= sp.byte_start && byte_pos < sp.byte_end {
            return sp.clone();
        }
    }
    StyleSpan {
        byte_start: 0,
        byte_end: usize::MAX,
        font_id: None,
        font_size_px: options.default_font_size_px,
        weight: 400,
        italic: false,
        color: options.default_color,
    }
}

fn wrap_hard_line(
    line: &str,
    base_offset: usize,
    spans: &[StyleSpan],
    fonts: &[FontFace],
    options: &LayoutOptions,
) -> Result<Vec<(usize, usize)>, TextError> {
    if line.is_empty() || !options.max_width.is_finite() {
        return Ok(vec![(base_offset, base_offset + line.len())]);
    }

    let breaks = find_break_opportunities(line);
    let mut wrapped = Vec::new();
    let mut line_start_rel = 0usize;
    let mut last_fit_break = 0usize;
    let mut cur_width = 0.0f32;
    let mut prev_break = 0usize;

    for brk in breaks {
        let seg = &line[prev_break..brk];
        let seg_trimmed = seg.trim_end_matches([' ', '\t']);
        let seg_width = measure_segment_width(seg, base_offset + prev_break, spans, fonts, options)?;
        let trimmed_width = if seg_trimmed.len() == seg.len() {
            seg_width
        } else {
            measure_segment_width(seg_trimmed, base_offset + prev_break, spans, fonts, options)?
        };

        if prev_break == line_start_rel {
            if trimmed_width <= options.max_width {
                cur_width = seg_width;
                last_fit_break = brk;
            } else {
                // Word alone exceeds max_width: break on char boundaries.
                let mut pos = line_start_rel;
                let mut acc = 0.0f32;
                for (ci, ch) in line[line_start_rel..brk].char_indices() {
                    let abs_ci = line_start_rel + ci;
                    let ce = abs_ci + ch.len_utf8();
                    let cw = measure_segment_width(
                        &line[abs_ci..ce],
                        base_offset + abs_ci,
                        spans,
                        fonts,
                        options,
                    )?;
                    if abs_ci > pos && acc + cw > options.max_width {
                        wrapped.push((base_offset + pos, base_offset + abs_ci));
                        pos = abs_ci;
                        acc = cw;
                    } else {
                        acc += cw;
                    }
                }
                line_start_rel = pos;
                cur_width = acc;
                last_fit_break = brk;
            }
        } else if cur_width + trimmed_width <= options.max_width {
            cur_width += seg_width;
            last_fit_break = brk;
        } else {
            let emit_end = trim_trailing_ws(line, line_start_rel, last_fit_break);
            wrapped.push((base_offset + line_start_rel, base_offset + emit_end));
            line_start_rel = last_fit_break;
            // Re-measure segment starting at new line_start_rel.
            if trimmed_width <= options.max_width {
                cur_width = seg_width;
                last_fit_break = brk;
            } else {
                let mut pos = line_start_rel;
                let mut acc = 0.0f32;
                for (ci, ch) in line[line_start_rel..brk].char_indices() {
                    let abs_ci = line_start_rel + ci;
                    let ce = abs_ci + ch.len_utf8();
                    let cw = measure_segment_width(
                        &line[abs_ci..ce],
                        base_offset + abs_ci,
                        spans,
                        fonts,
                        options,
                    )?;
                    if abs_ci > pos && acc + cw > options.max_width {
                        wrapped.push((base_offset + pos, base_offset + abs_ci));
                        pos = abs_ci;
                        acc = cw;
                    } else {
                        acc += cw;
                    }
                }
                line_start_rel = pos;
                cur_width = acc;
                last_fit_break = brk;
            }
        }

        prev_break = brk;
    }

    if line_start_rel < line.len() || wrapped.is_empty() {
        let emit_end = trim_trailing_ws(line, line_start_rel, line.len());
        wrapped.push((base_offset + line_start_rel, base_offset + emit_end));
    }

    Ok(wrapped)
}

fn trim_trailing_ws(line: &str, start: usize, end: usize) -> usize {
    let slice = &line[start..end];
    let trimmed = slice.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() && !slice.is_empty() {
        end
    } else {
        start + trimmed.len()
    }
}

fn measure_segment_width(
    seg: &str,
    abs_offset: usize,
    spans: &[StyleSpan],
    fonts: &[FontFace],
    options: &LayoutOptions,
) -> Result<f32, TextError> {
    if seg.is_empty() {
        return Ok(0.0);
    }
    let (_, w, _, _, _) = layout_single_line(seg, abs_offset, spans, fonts, options)?;
    Ok(w)
}

fn layout_single_line(
    line: &str,
    line_abs_offset: usize,
    spans: &[StyleSpan],
    fonts: &[FontFace],
    options: &LayoutOptions,
) -> Result<(Vec<GlyphRun>, f32, f32, f32, f32), TextError> {
    if line.is_empty() {
        let f = &fonts[0];
        let scale = options.default_font_size_px / (f.units_per_em() as f32);
        return Ok((
            Vec::new(),
            0.0,
            (f.ascender() as f32) * scale,
            (f.descender() as f32) * scale,
            (f.line_gap() as f32) * scale,
        ));
    }

    let bidi_runs = itemize_runs(line, options.base_level, options.disable_bidi);
    let mut glyph_runs = Vec::new();
    let mut pen_x = 0.0f32;
    let mut max_asc = 0.0f32;
    let mut min_desc = 0.0f32;
    let mut max_gap = 0.0f32;

    for tr in bidi_runs {
        let sub_pieces = split_range_by_spans(
            line_abs_offset + tr.byte_start,
            line_abs_offset + tr.byte_end,
            spans,
            options,
        );

        let ordered_pieces: Vec<(usize, usize, StyleSpan)> = if tr.direction == TextDirection::Rtl {
            sub_pieces.into_iter().rev().collect()
        } else {
            sub_pieces
        };

        for (abs_s, abs_e, sp) in ordered_pieces {
            let rel_s = abs_s - line_abs_offset;
            let rel_e = abs_e - line_abs_offset;
            let slice = &line[rel_s..rel_e];
            if slice.is_empty() {
                continue;
            }

            let prefer_bold = sp.weight >= 600;
            let font_segments: Vec<(usize, usize, usize)> = if let Some(explicit_id) = sp.font_id {
                if let Some(font) = fonts.get(explicit_id) {
                    let all_ok = slice
                        .chars()
                        .filter(|c| !c.is_control())
                        .all(|ch| font.glyph_index(ch).is_some());
                    if all_ok {
                        vec![(0, slice.len(), explicit_id)]
                    } else {
                        split_run_by_fallback(fonts, slice, 0, tr.script, prefer_bold, sp.italic)
                    }
                } else {
                    split_run_by_fallback(fonts, slice, 0, tr.script, prefer_bold, sp.italic)
                }
            } else {
                split_run_by_fallback(fonts, slice, 0, tr.script, prefer_bold, sp.italic)
            };

            let ordered_fonts: Vec<(usize, usize, usize)> = if tr.direction == TextDirection::Rtl {
                font_segments.into_iter().rev().collect()
            } else {
                font_segments
            };

            for (fs, fe, font_id) in ordered_fonts {
                let sub_text = &slice[fs..fe];
                let font = &fonts[font_id];
                let scale = sp.font_size_px / (font.units_per_em() as f32);

                max_asc = max_asc.max((font.ascender() as f32) * scale);
                min_desc = min_desc.min((font.descender() as f32) * scale);
                max_gap = max_gap.max((font.line_gap() as f32) * scale);

                let shaped = shape_run(font, sub_text, tr.script, tr.direction, &options.features)?;
                let mut glyphs = Vec::with_capacity(shaped.len());
                for sg in shaped {
                    let adv_x = (sg.x_advance as f32) * scale;
                    let gx = pen_x + (sg.x_offset as f32) * scale;
                    let gy = -(sg.y_offset as f32) * scale;
                    glyphs.push(LayoutGlyph {
                        glyph_id: sg.glyph_id,
                        cluster: (abs_s + fs) as u32 + sg.cluster,
                        x: gx,
                        y: gy,
                        advance_x: adv_x,
                    });
                    pen_x += adv_x;
                }

                glyph_runs.push(GlyphRun {
                    font_id,
                    font_size_px: sp.font_size_px,
                    color: sp.color,
                    direction: tr.direction,
                    script: tr.script,
                    glyphs,
                });
            }
        }
    }

    Ok((glyph_runs, pen_x, max_asc, min_desc, max_gap))
}

fn split_range_by_spans(
    abs_start: usize,
    abs_end: usize,
    spans: &[StyleSpan],
    options: &LayoutOptions,
) -> Vec<(usize, usize, StyleSpan)> {
    let mut points = vec![abs_start, abs_end];
    for sp in spans {
        if sp.byte_start > abs_start && sp.byte_start < abs_end {
            points.push(sp.byte_start);
        }
        if sp.byte_end > abs_start && sp.byte_end < abs_end {
            points.push(sp.byte_end);
        }
    }
    points.sort_unstable();
    points.dedup();

    let mut out = Vec::new();
    for w in points.windows(2) {
        if w[0] < w[1] {
            out.push((w[0], w[1], span_at(w[0], spans, options)));
        }
    }
    out
}
