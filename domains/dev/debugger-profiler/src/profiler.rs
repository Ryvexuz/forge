//! Call-stack sampling profiler, inclusive/self-time table, and SVG flame graph generator.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub self_us: u64,
    pub total_us: u64,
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
