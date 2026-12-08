use std::fmt::Write;

use crate::error::TextError;
use crate::layout::{GlyphRun, LayoutGlyph, LayoutLine, TextLayout};
use crate::shape::{ScriptTag, TextDirection};

pub const WIRE_MAGIC: &str = "bwtext";
pub const WIRE_VERSION: u32 = 1;

/// Encodes a `TextLayout` into the versioned `bwtext 1` wire format.
pub fn encode_layout(layout: &TextLayout) -> Result<String, TextError> {
    if !layout.width.is_finite() || !layout.height.is_finite() {
        return Err(TextError::WireFormat(
            "layout dimensions must be finite".to_string(),
        ));
    }

    let mut out = String::new();
    writeln!(out, "{WIRE_MAGIC} {WIRE_VERSION}")
        .map_err(|e| TextError::WireFormat(e.to_string()))?;
    writeln!(
        out,
        "layout {} {} {}",
        layout.width,
        layout.height,
        layout.lines.len()
    )
    .map_err(|e| TextError::WireFormat(e.to_string()))?;

    for line in &layout.lines {
        if !line.baseline_y.is_finite() || !line.height.is_finite() || !line.width.is_finite() {
            return Err(TextError::WireFormat(
                "line metrics must be finite".to_string(),
            ));
        }
        writeln!(
            out,
            "line {} {} {} {} {} {}",
            line.byte_start,
            line.byte_end,
            line.baseline_y,
            line.height,
            line.width,
            line.runs.len()
        )
        .map_err(|e| TextError::WireFormat(e.to_string()))?;

        for run in &line.runs {
            if !run.font_size_px.is_finite() {
                return Err(TextError::WireFormat(
                    "run font_size_px must be finite".to_string(),
                ));
            }
            writeln!(
                out,
                "run {} {} {} {} {} {} {} {} {}",
                run.font_id,
                run.font_size_px,
                run.color[0],
                run.color[1],
                run.color[2],
                run.color[3],
                run.direction.as_str(),
                run.script.name(),
                run.glyphs.len()
            )
            .map_err(|e| TextError::WireFormat(e.to_string()))?;

            for g in &run.glyphs {
                if !g.x.is_finite() || !g.y.is_finite() || !g.advance_x.is_finite() {
                    return Err(TextError::WireFormat(
                        "glyph positions must be finite".to_string(),
                    ));
                }
                writeln!(
                    out,
                    "g {} {} {} {} {}",
                    g.glyph_id, g.cluster, g.x, g.y, g.advance_x
                )
                .map_err(|e| TextError::WireFormat(e.to_string()))?;
            }
        }
    }

    Ok(out)
}

/// Decodes a `bwtext 1` wire-format document back into a `TextLayout`.
pub fn decode_layout(wire: &str) -> Result<TextLayout, TextError> {
    let mut lines_iter = wire.lines();

    let header = lines_iter
        .next()
        .ok_or_else(|| TextError::WireFormat("empty wire payload".to_string()))?;
    let h_parts: Vec<&str> = header.split_ascii_whitespace().collect();
    if h_parts.len() != 2 || h_parts[0] != WIRE_MAGIC {
        return Err(TextError::WireFormat(format!(
            "expected '{WIRE_MAGIC} <version>' header, got '{header}'"
        )));
    }
    let version: u32 = h_parts[1]
        .parse()
        .map_err(|_| TextError::WireFormat(format!("invalid wire version: {}", h_parts[1])))?;
    if version != WIRE_VERSION {
        return Err(TextError::WireFormat(format!(
            "unsupported wire version: {version}"
        )));
    }

    let layout_line = lines_iter
        .next()
        .ok_or_else(|| TextError::WireFormat("missing layout record".to_string()))?;
    let l_parts: Vec<&str> = layout_line.split_ascii_whitespace().collect();
    if l_parts.len() != 4 || l_parts[0] != "layout" {
        return Err(TextError::WireFormat(format!(
            "invalid layout record: '{layout_line}'"
        )));
    }
    let width = parse_finite_f32(l_parts[1], "layout width")?;
    let height = parse_finite_f32(l_parts[2], "layout height")?;
    let line_count: usize = l_parts[3]
        .parse()
        .map_err(|_| TextError::WireFormat("invalid line_count".to_string()))?;

    let mut lines = Vec::with_capacity(line_count.min(1024));
    for _ in 0..line_count {
        let ln_rec = lines_iter
            .next()
            .ok_or_else(|| TextError::WireFormat("unexpected EOF reading line".to_string()))?;
        let p: Vec<&str> = ln_rec.split_ascii_whitespace().collect();
        if p.len() != 7 || p[0] != "line" {
            return Err(TextError::WireFormat(format!(
                "invalid line record: '{ln_rec}'"
            )));
        }
        let byte_start: usize = p[1]
            .parse()
            .map_err(|_| TextError::WireFormat("invalid byte_start".to_string()))?;
        let byte_end: usize = p[2]
            .parse()
            .map_err(|_| TextError::WireFormat("invalid byte_end".to_string()))?;
        let baseline_y = parse_finite_f32(p[3], "baseline_y")?;
        let ln_height = parse_finite_f32(p[4], "line height")?;
        let ln_width = parse_finite_f32(p[5], "line width")?;
        let run_count: usize = p[6]
            .parse()
            .map_err(|_| TextError::WireFormat("invalid run_count".to_string()))?;

        let mut runs = Vec::with_capacity(run_count.min(1024));
        for _ in 0..run_count {
            let r_rec = lines_iter
                .next()
                .ok_or_else(|| TextError::WireFormat("unexpected EOF reading run".to_string()))?;
            let rp: Vec<&str> = r_rec.split_ascii_whitespace().collect();
            if rp.len() != 10 || rp[0] != "run" {
                return Err(TextError::WireFormat(format!(
                    "invalid run record: '{r_rec}'"
                )));
            }
            let font_id: usize = rp[1]
                .parse()
                .map_err(|_| TextError::WireFormat("invalid font_id".to_string()))?;
            let font_size_px = parse_finite_f32(rp[2], "font_size_px")?;
            let r: u8 = rp[3]
                .parse()
                .map_err(|_| TextError::WireFormat("invalid color r".to_string()))?;
            let g: u8 = rp[4]
                .parse()
                .map_err(|_| TextError::WireFormat("invalid color g".to_string()))?;
            let b: u8 = rp[5]
                .parse()
                .map_err(|_| TextError::WireFormat("invalid color b".to_string()))?;
            let a: u8 = rp[6]
                .parse()
                .map_err(|_| TextError::WireFormat("invalid color a".to_string()))?;
            let direction = TextDirection::from_str_tag(rp[7])?;
            let script = ScriptTag::from_name(rp[8])?;
            let glyph_count: usize = rp[9]
                .parse()
                .map_err(|_| TextError::WireFormat("invalid glyph_count".to_string()))?;

            let mut glyphs = Vec::with_capacity(glyph_count.min(1024));
            for _ in 0..glyph_count {
                let g_rec = lines_iter.next().ok_or_else(|| {
                    TextError::WireFormat("unexpected EOF reading glyph".to_string())
                })?;
                let gp: Vec<&str> = g_rec.split_ascii_whitespace().collect();
                if gp.len() != 6 || gp[0] != "g" {
                    return Err(TextError::WireFormat(format!(
                        "invalid glyph record: '{g_rec}'"
                    )));
                }
                let glyph_id: u16 = gp[1]
                    .parse()
                    .map_err(|_| TextError::WireFormat("invalid glyph_id".to_string()))?;
                let cluster: u32 = gp[2]
                    .parse()
                    .map_err(|_| TextError::WireFormat("invalid cluster".to_string()))?;
                let x = parse_finite_f32(gp[3], "glyph x")?;
                let y = parse_finite_f32(gp[4], "glyph y")?;
                let advance_x = parse_finite_f32(gp[5], "glyph advance_x")?;
                glyphs.push(LayoutGlyph {
                    glyph_id,
                    cluster,
                    x,
                    y,
                    advance_x,
                });
            }

            runs.push(GlyphRun {
                font_id,
                font_size_px,
                color: [r, g, b, a],
                direction,
                script,
                glyphs,
            });
        }

        lines.push(LayoutLine {
            byte_start,
            byte_end,
            baseline_y,
            height: ln_height,
            width: ln_width,
            runs,
        });
    }

    if let Some(extra) = lines_iter.find(|l| !l.trim().is_empty()) {
        return Err(TextError::WireFormat(format!(
            "unexpected trailing wire record: '{extra}'"
        )));
    }

    Ok(TextLayout {
        width,
        height,
        lines,
    })
}

fn parse_finite_f32(tok: &str, field: &str) -> Result<f32, TextError> {
    let v: f32 = tok
        .parse()
        .map_err(|_| TextError::WireFormat(format!("invalid float for {field}: '{tok}'")))?;
    if !v.is_finite() {
        return Err(TextError::WireFormat(format!(
            "non-finite float for {field}: '{tok}'"
        )));
    }
    Ok(v)
}
