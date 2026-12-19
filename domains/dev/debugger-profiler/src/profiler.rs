//! Call-stack sampling profiler, inclusive/self-time table, and SVG flame graph generator.

use std::collections::BTreeMap;

mod formats;

pub use formats::{CallTreeView, PerfImportStats};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub self_us: u64,
    pub total_us: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrameDiff {
    pub symbol: String,
    pub baseline_self_us: u64,
    pub current_self_us: u64,
    pub self_delta_us: i128,
    pub baseline_total_us: u64,
    pub current_total_us: u64,
    pub total_delta_us: i128,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileDiff {
    pub baseline_total_us: u64,
    pub current_total_us: u64,
    pub total_delta_us: i128,
    pub frames: BTreeMap<String, FrameDiff>,
}

#[derive(Debug, Clone, Default)]
pub struct StackProfiler {
    folded: BTreeMap<String, u64>,
    pub total_us: u64,
}

impl StackProfiler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_sample(&mut self, stack_bottom_up: &[&str], weight_us: u64) {
        if stack_bottom_up.is_empty() || weight_us == 0 {
            return;
        }
        let key = stack_bottom_up.join(";");
        *self.folded.entry(key).or_insert(0) += weight_us;
        self.total_us += weight_us;
    }

    pub fn to_folded_text(&self) -> String {
        let mut lines = Vec::with_capacity(self.folded.len());
        for (stack, weight) in &self.folded {
            lines.push(format!("{stack} {weight}"));
        }
        lines.join("\n")
    }

    pub fn from_folded_text(text: &str) -> Result<Self, String> {
        let mut profiler = Self::new();
        profiler.merge_folded_text(text)?;
        Ok(profiler)
    }

    pub fn merge_folded_text(&mut self, text: &str) -> Result<usize, String> {
        let mut staged: BTreeMap<String, u64> = BTreeMap::new();
        let mut staged_total = 0_u64;
        let mut merged_lines = 0_usize;

        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim_matches(|c| c == '\r' || c == '\n').trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }

            let Some(split_idx) = trimmed.rfind(|c: char| c.is_ascii_whitespace()) else {
                return Err(format!(
                    "line {line_no}: expected '<stack> <weight_us>', got {trimmed:?}"
                ));
            };

            let stack_part = trimmed[..split_idx].trim_end_matches(|c: char| c.is_ascii_whitespace());
            let weight_part = &trimmed[split_idx + 1..];

            if stack_part.is_empty() {
                return Err(format!("line {line_no}: missing stack frames"));
            }
            for (seg_idx, segment) in stack_part.split(';').enumerate() {
                if segment.trim().is_empty() {
                    return Err(format!(
                        "line {line_no}: empty or blank frame segment at index {seg_idx}"
                    ));
                }
            }

            if weight_part.is_empty() || !weight_part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!(
                    "line {line_no}: invalid weight {weight_part:?}, expected positive integer"
                ));
            }
            let weight: u64 = weight_part.parse().map_err(|_| {
                format!("line {line_no}: weight {weight_part:?} overflows u64")
            })?;
            if weight == 0 {
                return Err(format!("line {line_no}: weight must be greater than zero"));
            }

            let new_staged_entry = staged
                .get(stack_part)
                .copied()
                .unwrap_or(0)
                .checked_add(weight)
                .ok_or_else(|| {
                    format!("line {line_no}: weight overflow for stack {stack_part:?}")
                })?;
            let existing_entry = self.folded.get(stack_part).copied().unwrap_or(0);
            existing_entry.checked_add(new_staged_entry).ok_or_else(|| {
                format!("line {line_no}: merged weight overflow for stack {stack_part:?}")
            })?;

            let new_staged_total = staged_total
                .checked_add(weight)
                .ok_or_else(|| format!("line {line_no}: total_us overflow"))?;
            self.total_us
                .checked_add(new_staged_total)
                .ok_or_else(|| format!("line {line_no}: merged total_us overflow"))?;

            staged.insert(stack_part.to_string(), new_staged_entry);
            staged_total = new_staged_total;
            merged_lines += 1;
        }

        for (stack, weight) in staged {
            *self.folded.entry(stack).or_insert(0) += weight;
        }
        self.total_us += staged_total;
        Ok(merged_lines)
    }

    pub fn top_self(&self, limit: usize) -> Vec<(String, FrameStats)> {
        let mut items: Vec<(String, FrameStats)> = self.function_totals().into_iter().collect();
        items.sort_by(|(sym_a, stats_a), (sym_b, stats_b)| {
            stats_b
                .self_us
                .cmp(&stats_a.self_us)
                .then_with(|| sym_a.cmp(sym_b))
        });
        items.truncate(limit);
        items
    }

    pub fn top_total(&self, limit: usize) -> Vec<(String, FrameStats)> {
        let mut items: Vec<(String, FrameStats)> = self.function_totals().into_iter().collect();
        items.sort_by(|(sym_a, stats_a), (sym_b, stats_b)| {
            stats_b
                .total_us
                .cmp(&stats_a.total_us)
                .then_with(|| sym_a.cmp(sym_b))
        });
        items.truncate(limit);
        items
    }

    pub fn diff_against(&self, baseline: &StackProfiler) -> ProfileDiff {
        let baseline_totals = baseline.function_totals();
        let current_totals = self.function_totals();
        let mut frames: BTreeMap<String, FrameDiff> = BTreeMap::new();

        for (sym, base) in &baseline_totals {
            let curr = current_totals.get(sym).cloned().unwrap_or_default();
            frames.insert(
                sym.clone(),
                FrameDiff {
                    symbol: sym.clone(),
                    baseline_self_us: base.self_us,
                    current_self_us: curr.self_us,
                    self_delta_us: i128::from(curr.self_us) - i128::from(base.self_us),
                    baseline_total_us: base.total_us,
                    current_total_us: curr.total_us,
                    total_delta_us: i128::from(curr.total_us) - i128::from(base.total_us),
                },
            );
        }
        for (sym, curr) in current_totals {
            frames.entry(sym.clone()).or_insert_with(|| FrameDiff {
                symbol: sym,
                baseline_self_us: 0,
                current_self_us: curr.self_us,
                self_delta_us: i128::from(curr.self_us),
                baseline_total_us: 0,
                current_total_us: curr.total_us,
                total_delta_us: i128::from(curr.total_us),
            });
        }

        ProfileDiff {
            baseline_total_us: baseline.total_us,
            current_total_us: self.total_us,
            total_delta_us: i128::from(self.total_us) - i128::from(baseline.total_us),
            frames,
        }
    }

    pub fn function_totals(&self) -> BTreeMap<String, FrameStats> {
        let mut map: BTreeMap<String, FrameStats> = BTreeMap::new();
        for (stack, &weight) in &self.folded {
            let parts: Vec<&str> = stack.split(';').collect();
            for (idx, &sym) in parts.iter().enumerate() {
                let entry = map.entry(sym.to_string()).or_default();
                entry.total_us += weight;
                if idx + 1 == parts.len() {
                    entry.self_us += weight;
                }
            }
        }
        map
    }

    pub fn render_flamegraph_svg(&self, title: &str, width_px: u32) -> String {
        let total = self.total_us.max(1) as f64;
        let max_depth = self
            .folded
            .keys()
            .map(|k| k.split(';').count())
            .max()
            .unwrap_or(1);
        let row_h = 18_u32;
        let top_pad = 28_u32;
        let height_px = top_pad + (max_depth as u32 + 1) * row_h + 12;

        // Aggregate spans per level in deterministic folded order.
        let mut x_cursor = 0_u64;
        let mut spans: Vec<(usize, f64, f64, &str, u64)> = Vec::new();
        for (stack, &weight) in &self.folded {
            let x0 = (x_cursor as f64 / total) * f64::from(width_px);
            let w = (weight as f64 / total) * f64::from(width_px);
            for (depth, sym) in stack.split(';').enumerate() {
                spans.push((depth, x0, w.max(0.5), sym, weight));
            }
            x_cursor += weight;
        }

        let title = xml_escape(title);
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width_px}" height="{height_px}" viewBox="0 0 {width_px} {height_px}"><rect width="100%" height="100%" fill="#1e1e24"/><text x="10" y="18" fill="#f0f0f0" font-size="13" font-family="monospace">{title}</text>"##
        );
        for (depth, x, w, sym, weight) in spans {
            let y = height_px - 10 - (depth as u32 + 1) * row_h;
            let hue_hash = sym.bytes().fold(0_u32, |a, b| a.wrapping_mul(31).wrapping_add(u32::from(b)));
            let r = 180 + (hue_hash % 65);
            let g = 80 + ((hue_hash >> 4) % 110);
            let b = 45 + ((hue_hash >> 8) % 60);
            let sym = xml_escape(sym);
            svg.push_str(&format!(
                r##"<g><title>{sym} ({weight} us)</title><rect x="{x:.2}" y="{y}" width="{w:.2}" height="{}" fill="rgb({r},{g},{b})" stroke="#1e1e24" stroke-width="0.5"/></g>"##,
                row_h - 1
            ));
        }
        svg.push_str("</svg>");
        svg
    }

    pub fn render_diff_flamegraph_svg(
        &self,
        baseline: &StackProfiler,
        title: &str,
        width_px: u32,
    ) -> String {
        let row_h = 18_u32;
        let top_pad = 28_u32;
        let max_depth = self
            .folded
            .keys()
            .map(|k| k.split(';').count())
            .max()
            .unwrap_or(1);
        let height_px = top_pad + (max_depth as u32 + 1) * row_h + 12;
        let escaped_title = xml_escape(title);
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width_px}" height="{height_px}" viewBox="0 0 {width_px} {height_px}"><rect width="100%" height="100%" fill="#1e1e24"/><text x="10" y="18" fill="#f0f0f0" font-size="13" font-family="monospace">{escaped_title}</text>"##
        );

        if self.folded.is_empty() || self.total_us == 0 {
            svg.push_str("</svg>");
            return svg;
        }

        let total = self.total_us as f64;
        let mut x_cursor = 0_u64;
        for (stack, &current_weight) in &self.folded {
            let baseline_weight = baseline.folded.get(stack).copied().unwrap_or(0);
            let delta = i128::from(current_weight) - i128::from(baseline_weight);
            let fill = diff_fill_color(delta, current_weight.max(baseline_weight));
            let x = (x_cursor as f64 / total) * f64::from(width_px);
            let w = ((current_weight as f64 / total) * f64::from(width_px)).max(0.5);
            for (depth, sym) in stack.split(';').enumerate() {
                let y = height_px - 10 - (depth as u32 + 1) * row_h;
                let escaped_sym = xml_escape(sym);
                svg.push_str(&format!(
                    r##"<g><title>{escaped_sym} ({current_weight} us, delta {delta:+} us)</title><rect x="{x:.2}" y="{y}" width="{w:.2}" height="{}" fill="{fill}" stroke="#1e1e24" stroke-width="0.5"/></g>"##,
                    row_h - 1
                ));
            }
            x_cursor += current_weight;
        }

        svg.push_str("</svg>");
        svg
    }
}

fn diff_fill_color(delta: i128, reference: u64) -> String {
    if delta == 0 {
        return "rgb(160,160,160)".to_string();
    }
    let denom = u128::from(reference.max(1));
    let mag = (delta.unsigned_abs().min(denom) as f64 / denom as f64).clamp(0.0, 1.0);
    let intensity = (mag * 130.0).round() as u8;
    if delta > 0 {
        let r = 200_u8.saturating_add((mag * 45.0).round() as u8);
        let gb = 175_u8.saturating_sub(intensity);
        format!("rgb({r},{gb},{gb})")
    } else {
        let b = 200_u8.saturating_add((mag * 45.0).round() as u8);
        let rg = 175_u8.saturating_sub(intensity);
        format!("rgb({rg},{rg},{b})")
    }
}

/// Escapes text for XML character data and attribute values. Characters that XML 1.0
/// forbids (C0 controls other than tab, newline and carriage return) become U+FFFD.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if u32::from(c) < 0x20 || c == '\u{fffe}' || c == '\u{ffff}' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flamegraph_escapes_xml_special_characters_in_title_and_symbols() {
        let mut profiler = StackProfiler::new();
        profiler.record_sample(
            &[
                "main",
                "core::ptr::drop_in_place<alloc::vec::Vec<u8>>",
                "<&T as Debug>::fmt\"'\u{1}",
            ],
            40,
        );
        let svg = profiler.render_flamegraph_svg("A<B> & \"C\" 'D'", 800);
        assert!(svg.contains(">A&lt;B&gt; &amp; &quot;C&quot; &apos;D&apos;</text>"));
        assert!(svg.contains(
            "<title>core::ptr::drop_in_place&lt;alloc::vec::Vec&lt;u8&gt;&gt; (40 us)</title>"
        ));
        assert!(
            svg.contains("<title>&lt;&amp;T as Debug&gt;::fmt&quot;&apos;\u{fffd} (40 us)</title>")
        );
        assert!(!svg.contains("drop_in_place<"));
        assert!(!svg.contains("<&"));
        assert!(!svg.contains('\u{1}'));
        assert_eq!(
            svg.matches('&').count(),
            svg.matches("&amp;").count()
                + svg.matches("&lt;").count()
                + svg.matches("&gt;").count()
                + svg.matches("&quot;").count()
                + svg.matches("&apos;").count()
        );
    }
}
