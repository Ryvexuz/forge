//! Where a line may end: a part of the rules of UAX #14, with those of Chinese and Japanese
//! typesetting. Thai, Lao, Khmer and Burmese do not write spaces between words. Finding their words
//! takes a dictionary, which is not here: they break where the text has a zero width space, or
//! anywhere between two letters that may stand apart when nothing else fits.

use unicode_script::{Script, UnicodeScript};
use unicode_segmentation::UnicodeSegmentation;

/// Shows as a hyphen when a line ends with it, and not at all otherwise.
pub const SOFT_HYPHEN: char = '\u{ad}';

/// May not begin a line.
const NOT_FIRST: &str = "、。，．・：；？！゛゜ヽヾゝゞ々ーぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶ\
    ’”）〕］｝〉》」』】〙〗〟｠»‐–—〜…‥%％‰°′″℃￠¢)]},.:;!?/｡｣､･ｧｨｩｪｫｬｭｮｯｰﾞﾟ";
/// May not end a line.
const NOT_LAST: &str = "（〔［｛〈《「『【〘〖〝｟‘“«([{$£¥￥＄￡€№#＃";

/// Signs that join what is around them.
fn joins(c: char) -> bool {
    matches!(
        c,
        '\u{a0}' | '\u{202f}' | '\u{2007}' | '\u{2011}' | '\u{2060}' | '\u{feff}' | '\u{200d}'
    )
}

/// Letters and signs with a line end on both sides of them.
fn stands_alone(c: char) -> bool {
    let script = c.script();
    matches!(script, Script::Han | Script::Hiragana | Script::Katakana | Script::Bopomofo | Script::Yi)
        || matches!(c, '\u{3000}'..='\u{30ff}' | '\u{31c0}'..='\u{31ff}' | '\u{fe30}'..='\u{fe4f}')
        // Fullwidth forms, without the Hangul among the halfwidth ones.
        || matches!(c, '\u{ff01}'..='\u{ff9f}' | '\u{ffe0}'..='\u{ffe6}')
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t')
}

/// Whether a line may end between two letters, neither of which is a space.
fn between(before: Option<char>, a: char, b: char) -> bool {
    if is_space(b) || b == '\u{200b}' || joins(a) || joins(b) {
        return false;
    }
    match a {
        '\u{200b}' | SOFT_HYPHEN => return true,
        // Not "-5", and not the hyphens in front of an option.
        '-' | '\u{2010}' => {
            let word = before.is_some_and(char::is_alphanumeric);
            return word && b.is_alphabetic();
        }
        '\u{2013}' | '\u{2014}' => {
            let word = before.is_some_and(char::is_alphanumeric);
            return word && (b.is_alphabetic() || stands_alone(b)) && !NOT_FIRST.contains(b);
        }
        '\u{2002}'..='\u{2006}' | '\u{2008}'..='\u{200a}' | '\u{3000}' => return true,
        _ => {}
    }
    (stands_alone(a) || stands_alone(b)) && !NOT_FIRST.contains(b) && !NOT_LAST.contains(a)
}

/// Byte offsets where a line may end, in a text without line feeds. The last one is its end.
pub fn find_break_opportunities(line: &str) -> Vec<usize> {
    let mut breaks = Vec::new();
    // Marks and joined emoji stay with the letter they belong to.
    let mut before = None;
    let mut last: Option<char> = None;
    for (at, letter) in line.grapheme_indices(true) {
        let first = letter.chars().next().unwrap_or(' ');
        if let Some(a) = last {
            let ends = match is_space(a) {
                true => !is_space(first),
                false => between(before, a, first),
            };
            if ends {
                breaks.push(at);
            }
        }
        before = last;
        last = Some(match letter.chars().next_back() {
            // It belongs to the letter in front of it, and yet says what may follow.
            Some(end) if joins(end) || end == '\u{200b}' => end,
            _ => first,
        });
    }
    if breaks.last() != Some(&line.len()) {
        breaks.push(line.len());
    }
    breaks
}

/// Places in a word that is wider than the line where it may be cut, with 0 and its end.
pub(crate) fn cuts(word: &str) -> Vec<usize> {
    let mut out = vec![0];
    let mut last = None;
    for (at, letter) in word.grapheme_indices(true) {
        let first = letter.chars().next().unwrap_or(' ');
        if last.is_some_and(|a| may_cut(a, first)) {
            out.push(at);
        }
        last = Some(first);
    }
    out.push(word.len());
    out.dedup();
    out
}

fn may_cut(a: char, b: char) -> bool {
    // Lao lies in the same order as Thai, one block further.
    let thai = |c: char| match c {
        '\u{e80}'..='\u{eff}' => char::from_u32(c as u32 - 0x80).unwrap_or(c),
        c => c,
    };
    // Vowels written before their consonant, and those written behind it.
    let leads = matches!(thai(a), '\u{e40}'..='\u{e44}');
    let trails = matches!(
        thai(b),
        '\u{e2f}' | '\u{e30}' | '\u{e32}' | '\u{e33}' | '\u{e45}' | '\u{e46}'
    );
    let asian = stands_alone(a) || stands_alone(b);
    b != SOFT_HYPHEN
        && !leads
        && !trails
        && !(asian && (NOT_FIRST.contains(b) || NOT_LAST.contains(a)))
}

/// Characters that say something about their neighbours and have no picture. A font does not need
/// to have them.
pub fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
            | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}')
}

/// Accents and the like, which are drawn on the letter in front of them.
pub fn is_mark(c: char) -> bool {
    c.script() == Script::Inherited
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pieces that lines can be made of.
    fn pieces(line: &str) -> Vec<&str> {
        let mut at = 0;
        let ends = find_break_opportunities(line).into_iter();
        ends.map(|end| &line[std::mem::replace(&mut at, end)..end])
            .collect()
    }

    #[test]
    fn words_break_at_spaces_and_hyphens() {
        assert_eq!(pieces("two  words, one"), ["two  ", "words, ", "one"]);
        assert_eq!(
            pieces("a well-known co\u{2011}op"),
            ["a ", "well-", "known ", "co\u{2011}op"]
        );
        assert_eq!(
            pieces("at -5 or 3-4 --help"),
            ["at ", "-5 ", "or ", "3-4 ", "--help"]
        );
        assert_eq!(
            pieces("10\u{a0}km zu\u{ad}rück"),
            ["10\u{a0}km ", "zu\u{ad}", "rück"]
        );
        assert_eq!(pieces(""), [""]);
    }

    #[test]
    fn chinese_and_japanese_break_between_letters_and_keep_signs_where_they_belong() {
        assert_eq!(pieces("「開く」。次"), ["「開", "く」。", "次"]);
        assert_eq!(pieces("チャットへ"), ["チャッ", "ト", "へ"]);
        assert_eq!(
            pieces("获得30个金币！"),
            ["获", "得", "30", "个", "金", "币！"]
        );
        assert_eq!(pieces("价格$5（税）"), ["价", "格", "$5", "（税）"]);
        // A mark that is put on a letter goes with it.
        assert_eq!(pieces("か\u{3099}き"), ["か\u{3099}", "き"]);
    }

    #[test]
    fn korean_breaks_at_spaces_and_thai_where_it_says_so() {
        assert_eq!(pieces("열쇠가 필요합니다"), ["열쇠가 ", "필요합니다"]);
        assert_eq!(pieces("เปิด\u{200b}ประตู"), ["เปิด\u{200b}", "ประตู"]);
    }

    #[test]
    fn a_long_word_is_not_cut_inside_a_letter() {
        let cut = |word: &'static str| -> Vec<&str> {
            cuts(word).windows(2).map(|w| &word[w[0]..w[1]]).collect()
        };
        assert_eq!(cut("abc"), ["a", "b", "c"]);
        assert_eq!(cut("e\u{301}a"), ["e\u{301}", "a"]);
        assert_eq!(cut("เปิดน้ำ"), ["เปิ", "ด", "น้ำ"]);
        assert_eq!(cut(""), [""; 0]);
    }
}
