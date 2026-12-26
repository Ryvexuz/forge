//! Scripts besides Latin: which font shows a letter, by which rules, and where lines end.

use std::path::Path;

use text::font::FontFace;
use text::layout::{LayoutOptions, TextLayout, layout_text};
use text::shape::{ScriptTag, TextDirection};

const SIZE: f32 = 20.0;

fn fonts() -> Vec<FontFace> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts");
    ["latin_regular", "arabic", "hebrew", "scripts"]
        .map(|name| FontFace::from_file(&folder.join(format!("{name}.ttf"))).unwrap())
        .into()
}

fn lay_out(text: &str, width: f32, language: &str) -> TextLayout {
    let options = LayoutOptions {
        max_width: width,
        default_font_size_px: SIZE,
        language: language.into(),
        ..LayoutOptions::default()
    };
    layout_text(text, &[], &fonts(), &options).unwrap()
}

fn lines(text: &str, width: f32) -> Vec<&str> {
    let layout = lay_out(text, width, "");
    let ranges = layout.lines.iter();
    ranges
        .map(|line| &text[line.byte_start..line.byte_end])
        .collect()
}

/// Font and glyph of every letter, from left to right.
fn glyphs(layout: &TextLayout) -> Vec<(usize, u16)> {
    let runs = layout.lines.iter().flat_map(|line| &line.runs);
    runs.flat_map(|run| run.glyphs.iter().map(|g| (run.font_id, g.glyph_id)))
        .collect()
}

fn glyph(font: usize, letter: char) -> (usize, u16) {
    (font, fonts()[font].glyph_index(letter).unwrap())
}

#[test]
fn a_letter_comes_from_the_font_that_has_it() {
    let shown = glyphs(&lay_out("ab 開く", f32::INFINITY, ""));
    let latin = glyph(0, 'a').0;
    assert_eq!(shown[0], glyph(latin, 'a'));
    assert_eq!(shown[3..], [glyph(3, '開'), glyph(3, 'く')]);
    // One that no font has shows the sign for it and nothing breaks.
    assert_eq!(glyphs(&lay_out("\u{1f600}", f32::INFINITY, ""))[0].1, 0);
}

#[test]
fn letters_are_shaped_by_the_rules_of_their_script() {
    // The vowel is stored behind the consonant and written in front of it.
    let shown = lay_out("কে", f32::INFINITY, "bn");
    assert_eq!(shown.lines[0].runs[0].script.name(), "Bengali");
    assert_eq!(glyphs(&shown), [glyph(3, 'ে'), glyph(3, 'ক')]);
    // The name of every script can be read back, for stored layouts.
    let script = shown.lines[0].runs[0].script;
    assert_eq!(ScriptTag::from_name(script.name()), Ok(script));
    assert_eq!(
        ScriptTag::from_name("Thaa").unwrap().default_direction(),
        TextDirection::Rtl
    );
    assert!(ScriptTag::from_name("Klingon").is_err());
}

#[test]
fn a_language_gets_its_own_forms_of_a_letter() {
    let wide = |language| lay_out("直", f32::INFINITY, language).width;
    assert_eq!(wide("zh-Hans"), 20.0);
    assert_eq!(wide("ja"), 14.0);
    assert_eq!(wide("zh-Hant"), 16.0);
}

#[test]
fn chinese_and_japanese_fill_their_lines() {
    // Four letters fit. The closing signs stay with the letter in front of them.
    assert_eq!(lines("获得金币获得金币", 85.0), ["获得金币", "获得金币"]);
    assert_eq!(lines("開く開く。次", 85.0), ["開く開", "く。次"]);
    assert_eq!(lines("開く次「開く」", 85.0), ["開く次", "「開く」"]);
}

#[test]
fn thai_keeps_vowels_and_marks_with_their_letters() {
    // Without spaces in the text a line ends between letters, each 10 pixels wide.
    assert_eq!(lines("เปิดประตู", 35.0), ["เปิด", "ประ", "ตู"]);
    // A zero width space says where the words end.
    assert_eq!(lines("เปิด\u{200b}ประตู", 45.0), ["เปิด\u{200b}", "ประตู"]);
}

#[test]
fn a_soft_hyphen_shows_only_where_the_line_ends() {
    let text = "abc\u{ad}abc";
    assert_eq!(lines(text, 1000.0).len(), 1);
    let whole = glyphs(&lay_out(text, f32::INFINITY, ""));
    assert!(!whole.contains(&glyph(0, '-')));
    assert_eq!(
        lay_out(text, f32::INFINITY, "").width,
        lay_out("abcabc", f32::INFINITY, "").width
    );

    let narrow = lay_out("abc-", f32::INFINITY, "").width + 1.0;
    let broken = lay_out(text, narrow, "");
    assert_eq!(broken.lines.len(), 2);
    assert_eq!(
        broken.lines[0].width,
        lay_out("abc-", f32::INFINITY, "").width
    );
    assert_eq!(glyphs(&broken)[3], glyph(0, '-'));
    // Without room for the hyphen the letter in front of it goes down with it.
    let tight = lay_out("abc", f32::INFINITY, "").width + 1.0;
    assert_eq!(lines(text, tight), ["ab", "c\u{ad}", "abc"]);
}

#[test]
fn signs_without_a_picture_need_no_font_and_no_room() {
    // First strong isolate and its end, as put around names in a sentence.
    let isolated = lay_out("a\u{2068}bc\u{2069}", f32::INFINITY, "");
    let plain = lay_out("abc", f32::INFINITY, "");
    assert_eq!(isolated.width, plain.width);
    assert!(isolated.lines[0].runs.iter().all(|run| run.font_id == 0));
}

#[test]
fn every_line_of_a_paragraph_has_the_direction_of_the_whole() {
    // Hebrew with a Latin word at the start of its second line: that word is on the right.
    let text = "שלום שלום abc שלום";
    let first = lay_out("שלום שלום", f32::INFINITY, "").width;
    let layout = lay_out(text, first + 1.0, "");
    let second = &layout.lines[1];
    assert_eq!(&text[second.byte_start..second.byte_end], "abc שלום");
    let last = second.runs.last().unwrap();
    assert_eq!(last.direction, TextDirection::Ltr);
    assert_eq!(last.glyphs[0].glyph_id, glyph(0, 'a').1);
}
