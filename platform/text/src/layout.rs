use crate::bidi::{itemize_runs, paragraph_level};
pub use crate::breaks::find_break_opportunities;
use crate::breaks::{SOFT_HYPHEN, cuts, is_invisible};
use crate::error::TextError;
use crate::fallback::split_run_by_fallback;
use crate::font::FontFace;
use crate::shape::{FeatureSetting, ScriptTag, TextDirection, shape_run_in};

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
    /// The language of the text as a tag like `zh-Hant`, for fonts with forms of their own for it.
    /// Empty when it is not known.
    pub language: String,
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
            language: String::new(),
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
        // The whole paragraph has one direction, also in lines that begin with a foreign word.
        let base_level = options
            .base_level
            .or_else(|| Some(paragraph_level(hl_slice)));
        let wrapped_ranges = wrap_hard_line(
            hl_slice,
            hl_start,
            &normalized_spans,
            fonts,
            options,
            base_level,
        )?;

        for (line_start, line_end) in wrapped_ranges {
            let line_str = &text[line_start..line_end];
            let hyphen = line_end < hl_end && line_str.ends_with(SOFT_HYPHEN);
            let (runs, line_width, asc, desc, gap) = layout_single_line(
                line_str,
                line_start,
                hyphen,
                &normalized_spans,
                fonts,
                options,
                base_level,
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
    base_level: Option<u8>,
) -> Result<Vec<(usize, usize)>, TextError> {
    if line.is_empty() || !options.max_width.is_finite() {
        return Ok(vec![(base_offset, base_offset + line.len())]);
    }

    let most = options.max_width;
    let mut wrapped = Vec::new();
    // The line begins here, its words so far end here, and so wide they are.
    let mut begin = 0usize;
    let mut end = 0usize;
    let mut width = 0.0f32;

    for next in find_break_opportunities(line) {
        let word = &line[end..next];
        let measure = |part: &str, hyphen| {
            measure_segment(
                part,
                base_offset + end,
                hyphen,
                spans,
                fonts,
                options,
                base_level,
            )
        };
        let full = measure(word, false)?.0;
        // A space at the end of a line needs no room, and a soft hyphen there does.
        let shown = word.trim_end_matches([' ', '\t']);
        let hyphen = shown.ends_with(SOFT_HYPHEN) && next < line.len();
        let last = match shown.len() == word.len() && !hyphen {
            true => full,
            false => measure(shown, hyphen)?.0,
        };
        if end > begin && width + last > most {
            wrapped.push((
                base_offset + begin,
                base_offset + trim_trailing_ws(line, begin, end),
            ));
            begin = end;
            width = 0.0;
        }
        if width + last <= most {
            width += full;
        } else {
            // The word alone is wider than the line. Cut it between letters.
            let runs = measure(shown, hyphen)?.1;
            let mut advance = vec![0.0f32; shown.len()];
            for glyph in runs.iter().flat_map(|run| &run.glyphs) {
                let at = (glyph.cluster as usize).saturating_sub(base_offset + end);
                if let Some(slot) = advance.get_mut(at) {
                    *slot += glyph.advance_x;
                }
            }
            for part in cuts(shown).windows(2) {
                let wide: f32 = advance[part[0]..part[1]].iter().sum();
                if end + part[0] > begin && width + wide > most {
                    wrapped.push((base_offset + begin, base_offset + end + part[0]));
                    begin = end + part[0];
                    width = 0.0;
                }
                width += wide;
            }
            width += full - last;
        }
        end = next;
    }

    if begin < line.len() || wrapped.is_empty() {
        let emit_end = trim_trailing_ws(line, begin, line.len());
        wrapped.push((base_offset + begin, base_offset + emit_end));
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

/// Width of a part of a line, and its runs.
fn measure_segment(
    seg: &str,
    abs_offset: usize,
    hyphen: bool,
    spans: &[StyleSpan],
    fonts: &[FontFace],
    options: &LayoutOptions,
    base_level: Option<u8>,
) -> Result<(f32, Vec<GlyphRun>), TextError> {
    if seg.is_empty() {
        return Ok((0.0, Vec::new()));
    }
    let (runs, width, _, _, _) =
        layout_single_line(seg, abs_offset, hyphen, spans, fonts, options, base_level)?;
    Ok((width, runs))
}

/// `hyphen` shows the soft hyphen that the line ends with.
fn layout_single_line(
    line: &str,
    line_abs_offset: usize,
    hyphen: bool,
    spans: &[StyleSpan],
    fonts: &[FontFace],
    options: &LayoutOptions,
    base_level: Option<u8>,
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

    let bidi_runs = itemize_runs(line, base_level, options.disable_bidi);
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
                        .filter(|c| !is_invisible(*c))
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

                let ends = hyphen && rel_s + fe == line.len();
                let with_hyphen =
                    ends.then(|| format!("{}-", sub_text.trim_end_matches(SOFT_HYPHEN)));
                let shaped = shape_run_in(
                    font,
                    with_hyphen.as_deref().unwrap_or(sub_text),
                    (tr.script, &options.language),
                    tr.direction,
                    &options.features,
                )?;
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
    if spans.len() == 1 && spans[0].byte_start <= abs_start && spans[0].byte_end >= abs_end {
        return vec![(abs_start, abs_end, spans[0].clone())];
    }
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
