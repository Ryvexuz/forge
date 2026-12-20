//! Tests for `semantic_index::line_index`.

use semantic_index::line_index::{ColumnEncoding, LineCol, LineIndex, LineIndexError};

const ENCODINGS: [ColumnEncoding; 3] = [
    ColumnEncoding::Utf8,
    ColumnEncoding::Utf16,
    ColumnEncoding::Utf32,
];

fn lc(line: u32, col: u32) -> LineCol {
    LineCol { line, col }
}

fn pos(idx: &LineIndex, offset: usize, enc: ColumnEncoding) -> LineCol {
    idx.offset_to_line_col(offset, enc).expect("valid offset")
}

fn off(idx: &LineIndex, line: u32, col: u32, enc: ColumnEncoding) -> usize {
    idx.line_col_to_offset(lc(line, col), enc)
        .expect("valid line/col")
}

/// Independent oracle: splits lines by hand and counts columns with `str`
/// methods. Returns `None` for offsets that are not valid positions.
fn oracle(text: &str, offset: usize, enc: ColumnEncoding) -> Option<LineCol> {
    if offset > text.len() || !text.is_char_boundary(offset) {
        return None;
    }
    let bytes = text.as_bytes();
    if offset > 0 && bytes[offset - 1] == b'\r' && bytes.get(offset) == Some(&b'\n') {
        return None;
    }
    let mut line = 0u32;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < offset {
        match bytes[i] {
            b'\n' => {
                line += 1;
                start = i + 1;
            }
            b'\r' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                line += 1;
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let prefix = &text[start..offset];
    let col = match enc {
        ColumnEncoding::Utf8 => prefix.len(),
        ColumnEncoding::Utf16 => prefix.encode_utf16().count(),
        ColumnEncoding::Utf32 => prefix.chars().count(),
    };
    Some(lc(line, u32::try_from(col).unwrap()))
}

const CORPUS: &[&str] = &[
    "",
    "a",
    "\n",
    "\r",
    "\r\n",
    "\r\r\n\n",
    "hello\nworld",
    "hello\r\nworld\r\n",
    "a\rb\nc\r\nd",
    "caf\u{e9} \u{4e16}\u{754c}\r\n\u{1F600}x\u{1F468}\u{200D}\u{1F469}\rend\n",
    "\u{1F600}\u{1F600}\n\u{e9}\u{e9}\u{e9}\r\n\r\n\u{10FFFF}",
    "plain ascii line\nmixed \u{3b1}\u{3b2}\u{3b3} line\r\n\u{1F680} rocket",
];

#[test]
fn empty_text_has_one_empty_line() {
    let idx = LineIndex::new("");
    assert_eq!(idx.line_count(), 1);
    assert!(idx.is_empty());
    assert_eq!(idx.line_start(0), Ok(0));
    assert_eq!(idx.line_range(0), Ok(0..0));
    for enc in ENCODINGS {
        assert_eq!(pos(&idx, 0, enc), lc(0, 0));
        assert_eq!(off(&idx, 0, 0, enc), 0);
    }
    assert_eq!(
        idx.offset_to_line_col(1, ColumnEncoding::Utf8),
        Err(LineIndexError::OffsetOutOfRange)
    );
}

#[test]
fn text_without_newline_is_single_line() {
    let idx = LineIndex::new("hello");
    assert_eq!(idx.line_count(), 1);
    assert_eq!(idx.line_range(0), Ok(0..5));
    assert_eq!(pos(&idx, 3, ColumnEncoding::Utf16), lc(0, 3));
    assert_eq!(off(&idx, 0, 5, ColumnEncoding::Utf32), 5);
}

#[test]
fn trailing_newline_adds_empty_last_line() {
    let idx = LineIndex::new("ab\n");
    assert_eq!(idx.line_count(), 2);
    assert_eq!(idx.line_range(0), Ok(0..2));
    assert_eq!(idx.line_range(1), Ok(3..3));
    assert_eq!(pos(&idx, 2, ColumnEncoding::Utf8), lc(0, 2));
    assert_eq!(pos(&idx, 3, ColumnEncoding::Utf8), lc(1, 0));
}

#[test]
fn crlf_counts_as_one_break() {
    let idx = LineIndex::new("ab\r\ncd");
    assert_eq!(idx.line_count(), 2);
    assert_eq!(idx.line_start(1), Ok(4));
    assert_eq!(pos(&idx, 2, ColumnEncoding::Utf8), lc(0, 2));
    assert_eq!(pos(&idx, 4, ColumnEncoding::Utf8), lc(1, 0));
    assert_eq!(pos(&idx, 6, ColumnEncoding::Utf8), lc(1, 2));
}

#[test]
fn lone_cr_is_a_line_break() {
    let idx = LineIndex::new("a\rb\r");
    assert_eq!(idx.line_count(), 3);
    assert_eq!(idx.line_start(1), Ok(2));
    assert_eq!(idx.line_start(2), Ok(4));
    assert_eq!(pos(&idx, 2, ColumnEncoding::Utf8), lc(1, 0));
    assert_eq!(pos(&idx, 3, ColumnEncoding::Utf8), lc(1, 1));
}

#[test]
fn mixed_line_endings() {
    let idx = LineIndex::new("a\nb\r\nc\rd\n\r\r\ne");
    // Lines: "a", "b", "c", "d", "", "", "e".
    assert_eq!(idx.line_count(), 7);
    let starts: Vec<usize> = (0..7).map(|l| idx.line_start(l).unwrap()).collect();
    assert_eq!(starts, vec![0, 2, 5, 7, 9, 10, 12]);
    let ranges: Vec<_> = (0..7).map(|l| idx.line_range(l).unwrap()).collect();
    assert_eq!(ranges, vec![0..1, 2..3, 5..6, 7..8, 9..9, 10..10, 12..13]);
}

#[test]
fn cr_followed_by_cr_lf_is_two_breaks() {
    let idx = LineIndex::new("\r\r\n");
    assert_eq!(idx.line_count(), 3);
    assert_eq!(idx.line_start(1), Ok(1));
    assert_eq!(idx.line_start(2), Ok(3));
}

#[test]
fn two_byte_char_columns() {
    let text = "caf\u{e9}!";
    let idx = LineIndex::new(text);
    // '!' sits at byte 5.
    assert_eq!(pos(&idx, 5, ColumnEncoding::Utf8), lc(0, 5));
    assert_eq!(pos(&idx, 5, ColumnEncoding::Utf16), lc(0, 4));
    assert_eq!(pos(&idx, 5, ColumnEncoding::Utf32), lc(0, 4));
    assert_eq!(off(&idx, 0, 4, ColumnEncoding::Utf16), 5);
    assert_eq!(off(&idx, 0, 5, ColumnEncoding::Utf32), 6);
}

#[test]
fn three_byte_cjk_columns() {
    let text = "x\u{4e16}\u{754c}y";
    let idx = LineIndex::new(text);
    // 'y' sits at byte 7.
    assert_eq!(pos(&idx, 7, ColumnEncoding::Utf8), lc(0, 7));
    assert_eq!(pos(&idx, 7, ColumnEncoding::Utf16), lc(0, 3));
    assert_eq!(pos(&idx, 7, ColumnEncoding::Utf32), lc(0, 3));
    assert_eq!(pos(&idx, 4, ColumnEncoding::Utf16), lc(0, 2));
    assert_eq!(off(&idx, 0, 2, ColumnEncoding::Utf32), 4);
    assert_eq!(
        idx.offset_to_line_col(2, ColumnEncoding::Utf16),
        Err(LineIndexError::NotCharBoundary)
    );
}

#[test]
fn four_byte_emoji_uses_two_utf16_units() {
    let text = "a\u{1F600}b";
    let idx = LineIndex::new(text);
    // 'b' sits at byte 5.
    assert_eq!(pos(&idx, 1, ColumnEncoding::Utf16), lc(0, 1));
    assert_eq!(pos(&idx, 5, ColumnEncoding::Utf8), lc(0, 5));
    assert_eq!(pos(&idx, 5, ColumnEncoding::Utf16), lc(0, 3));
    assert_eq!(pos(&idx, 5, ColumnEncoding::Utf32), lc(0, 2));
    assert_eq!(pos(&idx, 6, ColumnEncoding::Utf16), lc(0, 4));
    assert_eq!(off(&idx, 0, 3, ColumnEncoding::Utf16), 5);
    assert_eq!(off(&idx, 0, 4, ColumnEncoding::Utf16), 6);
    assert_eq!(off(&idx, 0, 2, ColumnEncoding::Utf32), 5);
}

#[test]
fn utf16_column_inside_surrogate_pair_is_rejected() {
    let idx = LineIndex::new("a\u{1F600}b\n\u{1F600}");
    assert_eq!(
        idx.line_col_to_offset(lc(0, 2), ColumnEncoding::Utf16),
        Err(LineIndexError::InsideSurrogatePair)
    );
    assert_eq!(
        idx.line_col_to_offset(lc(1, 1), ColumnEncoding::Utf16),
        Err(LineIndexError::InsideSurrogatePair)
    );
    // The same column is fine in UTF-32, where the emoji is one unit wide.
    assert_eq!(off(&idx, 1, 1, ColumnEncoding::Utf32), 11);
}

#[test]
fn utf8_column_inside_multibyte_char_is_rejected() {
    let idx = LineIndex::new("\u{e9}\u{4e16}");
    assert_eq!(
        idx.line_col_to_offset(lc(0, 1), ColumnEncoding::Utf8),
        Err(LineIndexError::NotCharBoundary)
    );
    assert_eq!(
        idx.line_col_to_offset(lc(0, 4), ColumnEncoding::Utf8),
        Err(LineIndexError::NotCharBoundary)
    );
    assert_eq!(off(&idx, 0, 2, ColumnEncoding::Utf8), 2);
}

#[test]
fn round_trip_sweep_over_mixed_corpus() {
    for text in CORPUS {
        let idx = LineIndex::new(text);
        for enc in ENCODINGS {
            for offset in 0..=text.len() + 2 {
                let got = idx.offset_to_line_col(offset, enc);
                match oracle(text, offset, enc) {
                    Some(expected) => {
                        assert_eq!(got, Ok(expected), "{text:?} offset {offset} {enc:?}");
                        assert_eq!(
                            idx.line_col_to_offset(expected, enc),
                            Ok(offset),
                            "{text:?} round trip {offset} {enc:?}"
                        );
                    }
                    None => assert!(got.is_err(), "{text:?} offset {offset} {enc:?}"),
                }
            }
        }
    }
}

#[test]
fn every_valid_line_col_maps_back_consistently() {
    for text in CORPUS {
        let idx = LineIndex::new(text);
        for enc in ENCODINGS {
            for line in 0..u32::try_from(idx.line_count()).unwrap() {
                let range = idx.line_range(line).unwrap();
                for col in 0..=u32::try_from(range.len()).unwrap() + 1 {
                    if let Ok(offset) = idx.line_col_to_offset(lc(line, col), enc) {
                        assert!(range.contains(&offset) || offset == range.end);
                        assert_eq!(pos(&idx, offset, enc), lc(line, col));
                    }
                }
            }
        }
    }
}

#[test]
fn line_starts_are_strictly_increasing() {
    for text in CORPUS {
        let idx = LineIndex::new(text);
        assert_eq!(idx.line_start(0), Ok(0));
        let starts: Vec<usize> = (0..u32::try_from(idx.line_count()).unwrap())
            .map(|l| idx.line_start(l).unwrap())
            .collect();
        assert!(starts.windows(2).all(|w| w[0] < w[1]), "{text:?}");
        assert!(starts.iter().all(|&s| s <= text.len()));
    }
}

#[test]
fn eof_offset_is_valid() {
    let text = "ab\n\u{1F600}";
    let idx = LineIndex::new(text);
    assert_eq!(pos(&idx, text.len(), ColumnEncoding::Utf8), lc(1, 4));
    assert_eq!(pos(&idx, text.len(), ColumnEncoding::Utf16), lc(1, 2));
    assert_eq!(pos(&idx, text.len(), ColumnEncoding::Utf32), lc(1, 1));
    assert_eq!(off(&idx, 1, 2, ColumnEncoding::Utf16), text.len());

    let trailing = LineIndex::new("x\r\n");
    assert_eq!(pos(&trailing, 3, ColumnEncoding::Utf8), lc(1, 0));
}

#[test]
fn offset_past_end_is_rejected() {
    let idx = LineIndex::new("abc");
    for enc in ENCODINGS {
        assert_eq!(
            idx.offset_to_line_col(4, enc),
            Err(LineIndexError::OffsetOutOfRange)
        );
        assert_eq!(
            idx.offset_to_line_col(usize::MAX, enc),
            Err(LineIndexError::OffsetOutOfRange)
        );
    }
}

#[test]
fn non_boundary_offset_is_rejected() {
    let idx = LineIndex::new("a\u{1F600}b");
    for offset in 2..5 {
        for enc in ENCODINGS {
            assert_eq!(
                idx.offset_to_line_col(offset, enc),
                Err(LineIndexError::NotCharBoundary)
            );
        }
    }
}

#[test]
fn offset_inside_crlf_is_rejected() {
    let idx = LineIndex::new("ab\r\ncd\r\n");
    for enc in ENCODINGS {
        assert_eq!(
            idx.offset_to_line_col(3, enc),
            Err(LineIndexError::NotCharBoundary)
        );
        assert_eq!(
            idx.offset_to_line_col(7, enc),
            Err(LineIndexError::NotCharBoundary)
        );
    }
    // The '\r' itself is the end-of-line position.
    assert_eq!(pos(&idx, 2, ColumnEncoding::Utf8), lc(0, 2));
}

#[test]
fn column_past_line_end_is_rejected() {
    let idx = LineIndex::new("ab\r\n\u{e9}\u{1F600}");
    for enc in ENCODINGS {
        assert_eq!(
            idx.line_col_to_offset(lc(0, 3), enc),
            Err(LineIndexError::ColumnOutOfRange)
        );
        assert_eq!(
            idx.line_col_to_offset(lc(0, u32::MAX), enc),
            Err(LineIndexError::ColumnOutOfRange)
        );
    }
    // Line 1 is 6 bytes, 3 UTF-16 units, 2 scalar values.
    assert_eq!(off(&idx, 1, 6, ColumnEncoding::Utf8), 10);
    assert_eq!(off(&idx, 1, 3, ColumnEncoding::Utf16), 10);
    assert_eq!(off(&idx, 1, 2, ColumnEncoding::Utf32), 10);
    for (enc, past) in [
        (ColumnEncoding::Utf8, 7),
        (ColumnEncoding::Utf16, 4),
        (ColumnEncoding::Utf32, 3),
    ] {
        assert_eq!(
            idx.line_col_to_offset(lc(1, past), enc),
            Err(LineIndexError::ColumnOutOfRange)
        );
    }
}

#[test]
fn line_out_of_range_is_rejected() {
    let idx = LineIndex::new("a\nb");
    assert_eq!(idx.line_start(2), Err(LineIndexError::LineOutOfRange));
    assert_eq!(idx.line_range(2), Err(LineIndexError::LineOutOfRange));
    assert_eq!(
        idx.line_start(u32::MAX),
        Err(LineIndexError::LineOutOfRange)
    );
    for enc in ENCODINGS {
        assert_eq!(
            idx.line_col_to_offset(lc(2, 0), enc),
            Err(LineIndexError::LineOutOfRange)
        );
    }
}

#[test]
fn line_range_excludes_terminators() {
    let text = "one\ntwo\r\nthree\rfour";
    let idx = LineIndex::new(text);
    let lines: Vec<&str> = (0..4).map(|l| &text[idx.line_range(l).unwrap()]).collect();
    assert_eq!(lines, vec!["one", "two", "three", "four"]);
    for l in 0..4 {
        let r = idx.line_range(l).unwrap();
        assert!(!text[r].contains(['\r', '\n']));
    }
}

#[test]
fn errors_display_and_compare() {
    let all = [
        LineIndexError::OffsetOutOfRange,
        LineIndexError::NotCharBoundary,
        LineIndexError::LineOutOfRange,
        LineIndexError::ColumnOutOfRange,
        LineIndexError::InsideSurrogatePair,
    ];
    let msgs: Vec<String> = all.iter().map(ToString::to_string).collect();
    for (i, a) in msgs.iter().enumerate() {
        assert!(!a.is_empty());
        for b in &msgs[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

#[test]
fn ascii_and_non_ascii_lines_mix() {
    let text = "abc\n\u{3b1}\u{3b2}\nxyz";
    let idx = LineIndex::new(text);
    assert_eq!(pos(&idx, 9, ColumnEncoding::Utf16), lc(2, 0));
    assert_eq!(pos(&idx, 11, ColumnEncoding::Utf32), lc(2, 2));
    assert_eq!(pos(&idx, 6, ColumnEncoding::Utf16), lc(1, 1));
    assert_eq!(off(&idx, 1, 2, ColumnEncoding::Utf32), 8);
    assert_eq!(idx.len(), text.len());
}
