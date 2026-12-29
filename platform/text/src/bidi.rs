use unicode_bidi::{BidiInfo, Level};
use unicode_script::{Script, UnicodeScript};

use crate::shape::{ScriptTag, TextDirection};

/// Result of UAX #9 bidirectional resolution on a single line/paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiResolved {
    /// Paragraph base embedding level (0 for LTR, 1 for RTL).
    pub para_level: u8,
    /// Resolved level per Unicode scalar value (`char`) in logical order.
    pub levels: Vec<u8>,
    /// Visual-to-logical character index map (`visual_order[visual_pos] == logical_char_idx`).
    pub visual_order: Vec<usize>,
}

/// Runs UAX #9 bidi resolution and visual reordering on `text`.
/// If `base_level` is `None`, auto-detects paragraph direction from first strong character.
pub fn resolve_bidi(text: &str, base_level: Option<u8>) -> BidiResolved {
    let default_level = base_level.map(Level::from);
    let bidi = BidiInfo::new(text, default_level);

    if bidi.paragraphs.is_empty() {
        return BidiResolved {
            para_level: base_level.unwrap_or(0),
            levels: Vec::new(),
            visual_order: Vec::new(),
        };
    }

    let para = &bidi.paragraphs[0];
    let para_level = para.level.number();
    let char_count = text.chars().count();
    let mut char_levels = Vec::with_capacity(char_count);
    let mut reordered_char_levels = Vec::with_capacity(char_count);

    // Raw resolved levels per char (before L1) and L1 levels for visual reordering.
    let l1_levels = bidi.reordered_levels(para, para.range.clone());
    for (byte_idx, _) in text.char_indices() {
        char_levels.push(bidi.levels[byte_idx].number());
        reordered_char_levels.push(l1_levels[byte_idx]);
    }

    let visual_order = BidiInfo::reorder_visual(&reordered_char_levels);

    BidiResolved {
        para_level,
        levels: char_levels,
        visual_order,
    }
}

/// The embedding level of a paragraph: 1 when its first letter with a direction runs to the left.
pub fn paragraph_level(text: &str) -> u8 {
    if text.is_ascii() {
        return 0;
    }
    let bidi = BidiInfo::new(text, None);
    bidi.paragraphs.first().map_or(0, |p| p.level.number())
}

/// The script a character belongs to.
pub fn classify_char_script(ch: char) -> ScriptTag {
    let cp = ch as u32;
    match cp {
        // Basic Latin, Latin-1 Supplement (letters), Latin Extended-A/B
        0x0041..=0x005A
        | 0x0061..=0x007A
        | 0x00C0..=0x00D6
        | 0x00D8..=0x00F6
        | 0x00F8..=0x024F
        | 0x1E00..=0x1EFF => ScriptTag::Latin,

        // Hebrew
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => ScriptTag::Hebrew,

        // Arabic + Arabic Supplement + Presentation Forms
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            ScriptTag::Arabic
        }

        // The ends of verses, which the scripts of India share.
        0x0964 | 0x0965 => ScriptTag::Common,

        // Devanagari + Devanagari Extended
        0x0900..=0x097F | 0xA8E0..=0xA8FF => ScriptTag::Devanagari,

        _ => match ch.script() {
            Script::Common | Script::Inherited | Script::Unknown => ScriptTag::Common,
            Script::Latin => ScriptTag::Latin,
            Script::Arabic => ScriptTag::Arabic,
            Script::Hebrew => ScriptTag::Hebrew,
            Script::Devanagari => ScriptTag::Devanagari,
            other => ScriptTag::Other(other),
        },
    }
}

/// A visually-ordered directional and script-homogeneous run of UTF-8 text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRun {
    pub byte_start: usize,
    pub byte_end: usize,
    pub level: u8,
    pub direction: TextDirection,
    pub script: ScriptTag,
}

/// Itemizes a single paragraph/line into visual runs split by bidi level and script.
/// If `disable_bidi` is true (used for planted-fault testing), emits LTR logical order without UAX #9.
pub fn itemize_runs(text: &str, base_level: Option<u8>, disable_bidi: bool) -> Vec<TextRun> {
    if text.is_empty() {
        return Vec::new();
    }

    // Fast path for single-line printable ASCII (plus tabs) at LTR base level 0:
    // every byte resolves to bidi level 0 and script Latin (with Common inheriting Latin).
    if (disable_bidi || base_level.unwrap_or(0) == 0)
        && text
            .bytes()
            .all(|b| (0x20..=0x7E).contains(&b) || b == b'\t')
    {
        return vec![TextRun {
            byte_start: 0,
            byte_end: text.len(),
            level: 0,
            direction: TextDirection::Ltr,
            script: ScriptTag::Latin,
        }];
    }

    if disable_bidi {
        // Fault path: ignore bidi levels/reordering and treat whole text as LTR.
        return split_by_script(text, 0, text.len(), 0);
    }

    let default_level = base_level.map(Level::from);
    let bidi = BidiInfo::new(text, default_level);
    let mut out = Vec::new();

    for para in &bidi.paragraphs {
        let (levels, level_runs) = bidi.visual_runs(para, para.range.clone());
        for level_run in level_runs {
            let lvl = levels[level_run.start].number();
            let sub = split_by_script(text, level_run.start, level_run.end, lvl);
            if lvl % 2 == 1 {
                // Inside an RTL level run, script sub-runs also display right-to-left.
                out.extend(sub.into_iter().rev());
            } else {
                out.extend(sub);
            }
        }
    }

    out
}

fn split_by_script(text: &str, byte_start: usize, byte_end: usize, level: u8) -> Vec<TextRun> {
    let slice = &text[byte_start..byte_end];
    if slice.is_empty() {
        return Vec::new();
    }

    let direction = if level % 2 == 1 {
        TextDirection::Rtl
    } else {
        TextDirection::Ltr
    };

    // Determine effective script for each char, propagating concrete script to Common chars.
    let mut chars_info: Vec<(usize, usize, ScriptTag)> = Vec::new();
    let mut last_concrete: Option<ScriptTag> = None;

    for (rel_idx, ch) in slice.char_indices() {
        let abs_start = byte_start + rel_idx;
        let abs_end = abs_start + ch.len_utf8();
        let sc = classify_char_script(ch);
        if sc != ScriptTag::Common {
            last_concrete = Some(sc);
        }
        chars_info.push((abs_start, abs_end, sc));
    }

    // Backfill leading Common characters with the first concrete script found, else Latin.
    let first_concrete = chars_info
        .iter()
        .find(|(_, _, sc)| *sc != ScriptTag::Common)
        .map(|(_, _, sc)| *sc)
        .unwrap_or(ScriptTag::Latin);

    let mut resolved_script = first_concrete;
    for (_, _, sc) in &mut chars_info {
        if *sc == ScriptTag::Common {
            *sc = resolved_script;
        } else {
            resolved_script = *sc;
        }
    }
    let _ = last_concrete;

    let mut runs = Vec::new();
    let mut cur_start = chars_info[0].0;
    let mut cur_end = chars_info[0].1;
    let mut cur_script = chars_info[0].2;

    for &(s, e, sc) in &chars_info[1..] {
        if sc == cur_script {
            cur_end = e;
        } else {
            runs.push(TextRun {
                byte_start: cur_start,
                byte_end: cur_end,
                level,
                direction,
                script: cur_script,
            });
            cur_start = s;
            cur_end = e;
            cur_script = sc;
        }
    }

    runs.push(TextRun {
        byte_start: cur_start,
        byte_end: cur_end,
        level,
        direction,
        script: cur_script,
    });

    runs
}
