use crate::breaks::is_invisible;
use crate::font::FontFace;
use crate::shape::ScriptTag;
use unicode_script::Script;

/// An ordered fallback chain of font faces.
#[derive(Debug, Clone, Default)]
pub struct FontRegistry {
    pub fonts: Vec<FontFace>,
}

impl FontRegistry {
    pub fn new(fonts: Vec<FontFace>) -> Self {
        Self { fonts }
    }

    pub fn push(&mut self, font: FontFace) -> usize {
        let id = self.fonts.len();
        self.fonts.push(font);
        id
    }

    pub fn get(&self, id: usize) -> Option<&FontFace> {
        self.fonts.get(id)
    }

    pub fn len(&self) -> usize {
        self.fonts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fonts.is_empty()
    }
}

/// Selects the best font index in `fonts` for `text` (avoiding `.notdef` / glyph 0).
/// Preference order:
/// 1. Font whose family/script hints match `script` and style (`prefer_bold`/`prefer_italic`) AND covers all chars.
/// 2. Any font covering all non-control chars in `text` (preferring style match).
/// 3. Font covering the most chars in `text`.
/// 4. Fallback `Some(0)` if `fonts` is non-empty, else `None`.
pub fn select_font_for_run(
    fonts: &[FontFace],
    text: &str,
    script: ScriptTag,
    prefer_bold: bool,
    prefer_italic: bool,
) -> Option<usize> {
    select_font_with_coverage(fonts, text, script, prefer_bold, prefer_italic).map(|(idx, _)| idx)
}

fn select_font_with_coverage(
    fonts: &[FontFace],
    text: &str,
    script: ScriptTag,
    prefer_bold: bool,
    prefer_italic: bool,
) -> Option<(usize, bool)> {
    if fonts.is_empty() {
        return None;
    }

    let visible_count = text.chars().filter(|&c| !is_invisible(c)).count();
    if visible_count == 0 {
        return Some((0, true));
    }

    let mut best_idx = 0usize;
    let mut best_score = i64::MIN;
    let mut best_all_covered = false;

    for (idx, font) in fonts.iter().enumerate() {
        let covered = text
            .chars()
            .filter(|&ch| !is_invisible(ch) && font.glyph_index(ch).is_some())
            .count();
        let all_covered = covered == visible_count;

        let mut score = (covered as i64) * 1000;
        if all_covered {
            score += 100_000;
        }
        if font_matches_script(font, script) {
            score += 500;
        }
        if font.is_bold() == prefer_bold {
            score += 100;
        }
        if font.is_italic() == prefer_italic {
            score += 50;
        }
        // Prefer earlier fonts in the fallback list on ties.
        score -= idx as i64;

        if score > best_score {
            best_score = score;
            best_idx = idx;
            best_all_covered = all_covered;
        }
    }

    Some((best_idx, best_all_covered))
}

/// Splits a text slice into sub-slices `[byte_start..byte_end]` with chosen font index
/// so that no character maps to `.notdef` when any font in `fonts` supports it.
pub fn split_run_by_fallback(
    fonts: &[FontFace],
    text: &str,
    base_offset: usize,
    script: ScriptTag,
    prefer_bold: bool,
    prefer_italic: bool,
) -> Vec<(usize, usize, usize)> {
    if text.is_empty() || fonts.is_empty() {
        return Vec::new();
    }
    if fonts.len() == 1 {
        return vec![(base_offset, base_offset + text.len(), 0)];
    }

    // Fast path: a single font covers the entire slice.
    if let Some((primary, true)) =
        select_font_with_coverage(fonts, text, script, prefer_bold, prefer_italic)
    {
        return vec![(base_offset, base_offset + text.len(), primary)];
    }

    let mut segments: Vec<(usize, usize, usize)> = Vec::new();
    let mut cur_font: Option<usize> = None;
    let mut seg_start = base_offset;
    let mut seg_end = base_offset;

    for (rel, ch) in text.char_indices() {
        let abs_start = base_offset + rel;
        let abs_end = abs_start + ch.len_utf8();

        let chosen = if is_invisible(ch) {
            cur_font.unwrap_or(0)
        } else if let Some(prev) = cur_font {
            if fonts[prev].glyph_index(ch).is_some() {
                prev
            } else {
                find_char_font(fonts, ch, script, prefer_bold, prefer_italic).unwrap_or(prev)
            }
        } else {
            find_char_font(fonts, ch, script, prefer_bold, prefer_italic).unwrap_or(0)
        };

        match cur_font {
            Some(prev) if prev == chosen => {
                seg_end = abs_end;
            }
            Some(prev) => {
                segments.push((seg_start, seg_end, prev));
                seg_start = abs_start;
                seg_end = abs_end;
                cur_font = Some(chosen);
            }
            None => {
                seg_start = abs_start;
                seg_end = abs_end;
                cur_font = Some(chosen);
            }
        }
    }

    if let Some(f) = cur_font {
        segments.push((seg_start, seg_end, f));
    }

    segments
}

fn find_char_font(
    fonts: &[FontFace],
    ch: char,
    script: ScriptTag,
    prefer_bold: bool,
    prefer_italic: bool,
) -> Option<usize> {
    let mut best: Option<(i64, usize)> = None;
    for (idx, font) in fonts.iter().enumerate() {
        if font.glyph_index(ch).is_some() {
            let mut score = 0i64;
            if font_matches_script(font, script) {
                score += 500;
            }
            if font.is_bold() == prefer_bold {
                score += 100;
            }
            if font.is_italic() == prefer_italic {
                score += 50;
            }
            score -= idx as i64;
            if best.is_none_or(|(bs, _)| score > bs) {
                best = Some((score, idx));
            }
        }
    }
    best.map(|(_, idx)| idx)
}

fn font_matches_script(font: &FontFace, script: ScriptTag) -> bool {
    let fam = font.family_lower();
    match script {
        ScriptTag::Latin
        | ScriptTag::Common
        | ScriptTag::Other(Script::Cyrillic | Script::Greek) => {
            fam.contains("latin") || fam.contains("sans") || fam.contains("serif")
        }
        ScriptTag::Arabic => fam.contains("arabic"),
        ScriptTag::Hebrew => fam.contains("hebrew"),
        ScriptTag::Devanagari => fam.contains("devanagari") || fam.contains("deva"),
        ScriptTag::Other(Script::Han | Script::Hiragana | Script::Katakana | Script::Bopomofo) => {
            fam.contains("cjk")
        }
        ScriptTag::Other(Script::Hangul) => fam.contains("cjk") || fam.contains("korean"),
        ScriptTag::Other(other) => fam.contains(&other.full_name().to_ascii_lowercase()),
    }
}
