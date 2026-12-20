//! Indentation style detection and leading-whitespace reindentation for in-memory text.

use std::fmt;

/// Errors returned by [`detect`] and [`reindent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndentDetectError {
    /// One or more [`DetectOptions`] fields are out of range.
    InvalidOptions(&'static str),
    /// [`reindent`] was given a [`IndentStyle::Mixed`] source or target style.
    AmbiguousStyle,
    /// A [`IndentStyle::Spaces`] width is outside the supported `1..=8` range.
    InvalidWidth(u8),
}

impl fmt::Display for IndentDetectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOptions(msg) => write!(f, "invalid indent detection options: {msg}"),
            Self::AmbiguousStyle => write!(f, "cannot reindent with a mixed indentation style"),
            Self::InvalidWidth(w) => write!(f, "invalid indentation width {w}: expected 1..=8"),
        }
    }
}

impl std::error::Error for IndentDetectError {}

/// Detected or requested indentation style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentStyle {
    /// Leading tabs.
    Tabs,
    /// Leading spaces with the given width per level (valid range `1..=8`).
    Spaces(u8),
    /// A mix of tab-indented and space-indented lines (or lines containing both).
    Mixed {
        /// Number of lines containing leading tab indentation.
        tabs: usize,
        /// Number of lines containing leading space indentation.
        spaces: usize,
    },
}

/// Line ending style observed in the input text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    /// Only `\n`.
    Lf,
    /// Only `\r\n`.
    CrLf,
    /// Only `\r`.
    Cr,
    /// Two or more distinct line ending styles were observed.
    Mixed,
    /// No line endings were present.
    None,
}

/// Configuration for [`detect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetectOptions {
    /// Maximum number of lines to inspect. Must be greater than 0.
    pub max_lines: usize,
    /// Minimum number of indented lines required before inferring a style.
    pub min_lines: usize,
    /// Fallback space width when too few lines are indented or no candidate width wins.
    /// Must be in `1..=8`.
    pub default_width: u8,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self {
            max_lines: 10_000,
            min_lines: 3,
            default_width: 4,
        }
    }
}

/// Result of running [`detect`] on a text slice.
#[derive(Debug, Clone, PartialEq)]
pub struct IndentReport {
    /// Inferred indentation style.
    pub style: IndentStyle,
    /// Confidence in `[0.0, 1.0]`.
    pub confidence: f64,
    /// Number of non-blank lines inspected (up to `opts.max_lines`).
    pub lines_considered: usize,
    /// Histogram of `|delta indent|` counts for space-indented transitions, widths `0..=8`.
    pub width_histogram: [usize; 9],
    /// Line ending style observed in the inspected lines.
    pub line_ending: LineEnding,
    /// 0-based indices of lines inconsistent with the inferred style, in ascending order.
    pub inconsistent_lines: Vec<usize>,
}

/// Candidate indentation widths evaluated by the delta method (ascending so ties pick smaller).
const CANDIDATE_WIDTHS: [usize; 4] = [2, 3, 4, 8];

/// Zero-allocation line iterator yielding `(line_content, line_ending)` pairs.
struct LineIter<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> LineIter<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }
}

impl<'a> Iterator for LineIter<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.text.as_bytes();
        if self.pos >= bytes.len() {
            return None;
        }
        let start = self.pos;
        let mut i = start;
        while i < bytes.len() {
            match bytes[i] {
                b'\r' => {
                    let end = if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                        i + 2
                    } else {
                        i + 1
                    };
                    self.pos = end;
                    return Some((&self.text[start..i], &self.text[i..end]));
                }
                b'\n' => {
                    let end = i + 1;
                    self.pos = end;
                    return Some((&self.text[start..i], &self.text[i..end]));
                }
                _ => i += 1,
            }
        }
        self.pos = bytes.len();
        Some((&self.text[start..], ""))
    }
}

fn validate_options(opts: &DetectOptions) -> Result<(), IndentDetectError> {
    if opts.max_lines == 0 {
        return Err(IndentDetectError::InvalidOptions(
            "max_lines must be greater than 0",
        ));
    }
    if !(1..=8).contains(&opts.default_width) {
        return Err(IndentDetectError::InvalidOptions(
            "default_width must be in 1..=8",
        ));
    }
    Ok(())
}

fn validate_style(style: IndentStyle) -> Result<(), IndentDetectError> {
    match style {
        IndentStyle::Tabs => Ok(()),
        IndentStyle::Spaces(w) if (1..=8).contains(&w) => Ok(()),
        IndentStyle::Spaces(w) => Err(IndentDetectError::InvalidWidth(w)),
        IndentStyle::Mixed { .. } => Err(IndentDetectError::AmbiguousStyle),
    }
}

fn count_leading_indent(line: &str) -> (usize, usize, usize) {
    let mut tabs = 0usize;
    let mut spaces = 0usize;
    let bytes = line.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        match bytes[idx] {
            b'\t' => tabs += 1,
            b' ' => spaces += 1,
            _ => break,
        }
        idx += 1;
    }
    (tabs, spaces, idx)
}

fn classify_line_ending(saw_lf: bool, saw_crlf: bool, saw_cr: bool) -> LineEnding {
    match (saw_lf, saw_crlf, saw_cr) {
        (false, false, false) => LineEnding::None,
        (true, false, false) => LineEnding::Lf,
        (false, true, false) => LineEnding::CrLf,
        (false, false, true) => LineEnding::Cr,
        _ => LineEnding::Mixed,
    }
}

/// Detect the indentation style and line endings used in `text`.
pub fn detect(text: &str, opts: &DetectOptions) -> Result<IndentReport, IndentDetectError> {
    validate_options(opts)?;

    let mut saw_lf = false;
    let mut saw_crlf = false;
    let mut saw_cr = false;

    let mut lines_considered = 0usize;
    let mut width_histogram = [0usize; 9];
    let mut prev_space_indent: Option<usize> = None;

    let mut tab_lines = Vec::<usize>::new();
    let mut space_lines = Vec::<(usize, usize)>::new();
    let mut both_lines = Vec::<usize>::new();

    for (line_idx, (content, ending)) in LineIter::new(text).take(opts.max_lines).enumerate() {
        match ending {
            "\n" => saw_lf = true,
            "\r\n" => saw_crlf = true,
            "\r" => saw_cr = true,
            _ => {}
        }

        if content.trim().is_empty() {
            continue;
        }
        lines_considered += 1;

        let (tabs, spaces, _) = count_leading_indent(content);
        match (tabs > 0, spaces > 0) {
            (false, false) => {
                if let Some(prev) = prev_space_indent {
                    let delta = prev;
                    if delta < width_histogram.len() {
                        width_histogram[delta] += 1;
                    }
                }
                prev_space_indent = Some(0);
            }
            (true, false) => {
                tab_lines.push(line_idx);
                prev_space_indent = None;
            }
            (false, true) => {
                space_lines.push((line_idx, spaces));
                if let Some(prev) = prev_space_indent {
                    let delta = spaces.abs_diff(prev);
                    if delta < width_histogram.len() {
                        width_histogram[delta] += 1;
                    }
                }
                prev_space_indent = Some(spaces);
            }
            (true, true) => {
                both_lines.push(line_idx);
                prev_space_indent = None;
            }
        }
    }

    let line_ending = classify_line_ending(saw_lf, saw_crlf, saw_cr);
    let indented_total = tab_lines.len() + space_lines.len() + both_lines.len();

    if indented_total == 0 || indented_total < opts.min_lines {
        return Ok(IndentReport {
            style: IndentStyle::Spaces(opts.default_width),
            confidence: 0.0,
            lines_considered,
            width_histogram,
            line_ending,
            inconsistent_lines: Vec::new(),
        });
    }

    let has_tabs = !tab_lines.is_empty() || !both_lines.is_empty();
    let has_spaces = !space_lines.is_empty() || !both_lines.is_empty();

    if has_tabs && !has_spaces {
        return Ok(IndentReport {
            style: IndentStyle::Tabs,
            confidence: 1.0,
            lines_considered,
            width_histogram,
            line_ending,
            inconsistent_lines: Vec::new(),
        });
    }

    if has_spaces && !has_tabs {
        let mut best_width: Option<usize> = None;
        let mut best_votes = 0usize;
        for &w in &CANDIDATE_WIDTHS {
            let votes = width_histogram[w];
            if votes > best_votes {
                best_votes = votes;
                best_width = Some(w);
            }
        }

        let total_votes: usize = width_histogram[1..].iter().sum();
        let (chosen_width, confidence) = match (best_width, total_votes) {
            (Some(w), total) if total > 0 => (w as u8, (best_votes as f64) / (total as f64)),
            _ => (opts.default_width, 0.0),
        };

        let width_usize = chosen_width as usize;
        let inconsistent_lines: Vec<usize> = space_lines
            .iter()
            .filter_map(|&(idx, spaces)| (spaces % width_usize != 0).then_some(idx))
            .collect();

        return Ok(IndentReport {
            style: IndentStyle::Spaces(chosen_width),
            confidence,
            lines_considered,
            width_histogram,
            line_ending,
            inconsistent_lines,
        });
    }

    let tabs = tab_lines.len() + both_lines.len();
    let spaces = space_lines.len() + both_lines.len();
    let total = tabs + spaces;
    let confidence = if total > 0 {
        (tabs.max(spaces) as f64) / (total as f64)
    } else {
        0.0
    };

    let mut inconsistent_lines = both_lines;
    if tab_lines.len() > space_lines.len() {
        inconsistent_lines.extend(space_lines.iter().map(|&(idx, _)| idx));
    } else if space_lines.len() > tab_lines.len() {
        inconsistent_lines.extend(tab_lines.iter().copied());
    }
    inconsistent_lines.sort_unstable();

    Ok(IndentReport {
        style: IndentStyle::Mixed { tabs, spaces },
        confidence,
        lines_considered,
        width_histogram,
        line_ending,
        inconsistent_lines,
    })
}

fn push_spaces(out: &mut String, count: usize) {
    out.extend(std::iter::repeat_n(' ', count));
}

fn push_tabs(out: &mut String, count: usize) {
    out.extend(std::iter::repeat_n('\t', count));
}

fn convert_leading_whitespace(leading: &str, from: IndentStyle, to: IndentStyle, out: &mut String) {
    match (from, to) {
        (IndentStyle::Tabs, IndentStyle::Tabs) => out.push_str(leading),
        (IndentStyle::Spaces(f), IndentStyle::Spaces(t)) if f == t => out.push_str(leading),
        (IndentStyle::Tabs, IndentStyle::Spaces(t)) => {
            let width = t as usize;
            for b in leading.bytes() {
                if b == b'\t' {
                    push_spaces(out, width);
                } else {
                    out.push(' ');
                }
            }
        }
        (IndentStyle::Spaces(f), IndentStyle::Tabs) => {
            let from_width = f as usize;
            let mut space_run = 0usize;
            for b in leading.bytes() {
                if b == b' ' {
                    space_run += 1;
                } else {
                    push_tabs(out, space_run / from_width);
                    push_spaces(out, space_run % from_width);
                    space_run = 0;
                    out.push('\t');
                }
            }
            push_tabs(out, space_run / from_width);
            push_spaces(out, space_run % from_width);
        }
        (IndentStyle::Spaces(f), IndentStyle::Spaces(t)) => {
            let from_width = f as usize;
            let to_width = t as usize;
            let mut space_run = 0usize;
            for b in leading.bytes() {
                if b == b' ' {
                    space_run += 1;
                } else {
                    let converted = (space_run / from_width) * to_width + (space_run % from_width);
                    push_spaces(out, converted);
                    space_run = 0;
                    out.push('\t');
                }
            }
            let converted = (space_run / from_width) * to_width + (space_run % from_width);
            push_spaces(out, converted);
        }
        (IndentStyle::Mixed { .. }, _) | (_, IndentStyle::Mixed { .. }) => {
            unreachable!("validated by validate_style")
        }
    }
}

/// Convert only the leading whitespace of each line in `text` from `from` to `to`,
/// preserving line endings and all content after the first non-indentation character.
pub fn reindent(
    text: &str,
    from: IndentStyle,
    to: IndentStyle,
) -> Result<String, IndentDetectError> {
    validate_style(from)?;
    validate_style(to)?;

    let mut out = String::with_capacity(text.len());
    for (content, ending) in LineIter::new(text) {
        let (_, _, ws_end) = count_leading_indent(content);
        let (leading, rest) = content.split_at(ws_end);
        convert_leading_whitespace(leading, from, to, &mut out);
        out.push_str(rest);
        out.push_str(ending);
    }
    Ok(out)
}
