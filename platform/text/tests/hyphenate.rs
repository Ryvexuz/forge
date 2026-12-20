use text::hyphenate::{HyphenError, HyphenOptions, HyphenPatterns};

/// Classic Liang thesis / TeXbook sample patterns matching `.hyphenation.`.
const LIANG_SAMPLE_PATTERNS: &str = "
    hy3ph
    he2n
    hena4
    hen5at
    1na
    n2at
    1tio
    2io
";

#[test]
fn classic_hyphenation_liang_sample() {
    let patterns = HyphenPatterns::parse(LIANG_SAMPLE_PATTERNS, "").unwrap();
    let breaks = patterns.hyphenate("hyphenation", HyphenOptions::default());
    assert_eq!(breaks, vec![2, 6]);
    assert_eq!(
        patterns.hyphenate_with("hyphenation", '\u{00AD}'),
        "hy\u{00AD}phen\u{00AD}ation"
    );
}

#[test]
fn classic_hyphenation_with_tight_mins() {
    let patterns =
        HyphenPatterns::parse(".h1y hy3ph he2n hena4 hen5at 1na n2at 1tio 2io", "").unwrap();
    // With left_min=1, the .h1y break at index 1 becomes visible.
    let opts = HyphenOptions::new(1, 1);
    assert_eq!(patterns.hyphenate("hyphenation", opts), vec![1, 2, 6]);
}

#[test]
fn classic_hyphenation_with_wider_mins() {
    let patterns = HyphenPatterns::parse(LIANG_SAMPLE_PATTERNS, "").unwrap();
    // left_min=3 drops break at 2; right_min=5 keeps 6 (11 - 5 = 6).
    assert_eq!(
        patterns.hyphenate("hyphenation", HyphenOptions::new(3, 5)),
        vec![6]
    );
    // right_min=6 drops break at 6 as well (11 - 6 = 5 < 6).
    assert!(
        patterns
            .hyphenate("hyphenation", HyphenOptions::new(3, 6))
            .is_empty()
    );
}

#[test]
fn word_shorter_than_left_plus_right_min() {
    let patterns = HyphenPatterns::parse("a1b1c1d1e", "").unwrap();
    let opts = HyphenOptions::new(2, 3);
    assert!(patterns.hyphenate("abcd", opts).is_empty());
    // Exact boundary length 5: [2, 5 - 3] = [2, 2] allows break at 2.
    assert_eq!(patterns.hyphenate("abcde", opts), vec![2]);
}

#[test]
fn exception_override_replaces_patterns() {
    let patterns = HyphenPatterns::parse(LIANG_SAMPLE_PATTERNS, "hy-phen-a-tion").unwrap();
    assert_eq!(
        patterns.hyphenate("hyphenation", HyphenOptions::default()),
        vec![2, 6, 7]
    );
    assert_eq!(
        patterns.hyphenate_with("hyphenation", '-'),
        "hy-phen-a-tion"
    );
}

#[test]
fn exception_with_no_hyphens_suppresses_breaks() {
    let patterns = HyphenPatterns::parse(LIANG_SAMPLE_PATTERNS, "hyphenation").unwrap();
    assert!(
        patterns
            .hyphenate("hyphenation", HyphenOptions::default())
            .is_empty()
    );
    assert_eq!(
        patterns.hyphenate_with("hyphenation", '\u{00AD}'),
        "hyphenation"
    );
}

#[test]
fn exception_respects_left_right_min() {
    let patterns = HyphenPatterns::parse("", "h-y-p-h-e-n-a-t-i-o-n").unwrap();
    let opts = HyphenOptions::new(2, 3);
    assert_eq!(
        patterns.hyphenate("hyphenation", opts),
        vec![2, 3, 4, 5, 6, 7, 8]
    );
}

#[test]
fn exception_case_insensitive_lookup() {
    let patterns = HyphenPatterns::parse("ta3ble", "TAB-LE").unwrap();
    let opts = HyphenOptions::new(2, 2);
    assert_eq!(patterns.hyphenate("table", opts), vec![3]);
    assert_eq!(patterns.hyphenate("Table", opts), vec![3]);
    assert_eq!(patterns.hyphenate("TABLE", opts), vec![3]);
}

#[test]
fn unicode_accented_word_and_byte_offsets() {
    // "résumé" bytes: r(0) é(1..3) s(3) u(4) m(5) é(6..8)
    let patterns = HyphenPatterns::parse("é1su u1mé", "").unwrap();
    let opts = HyphenOptions::new(2, 2);
    let chars = patterns.hyphenate("résumé", opts);
    let bytes = patterns.hyphenate_bytes("résumé", opts);
    assert_eq!(chars, vec![2, 4]);
    assert_eq!(bytes, vec![3, 5]);
    assert!(bytes.iter().all(|&b| "résumé".is_char_boundary(b)));
    assert_eq!(
        patterns.hyphenate_with_options("résumé", '\u{00AD}', opts),
        "ré\u{00AD}su\u{00AD}mé"
    );
}

#[test]
fn unicode_german_sharp_s_and_uppercase() {
    // "straße" chars: s(0) t(1) r(2) a(3) ß(4) e(5)
    // bytes:          s(0) t(1) r(2) a(3) ß(4..6) e(6)
    let patterns = HyphenPatterns::parse("a1ß tr1a", "").unwrap();
    let opts = HyphenOptions::new(2, 2);
    assert_eq!(patterns.hyphenate("straße", opts), vec![3, 4]);
    assert_eq!(patterns.hyphenate_bytes("straße", opts), vec![3, 4]);
    assert_eq!(
        patterns.hyphenate_with_options("straße", '\u{00AD}', opts),
        "str\u{00AD}a\u{00AD}ße"
    );

    // Capital sharp S U+1E9E lowercases to 'ß' (1 char -> 1 char, byte len 3 -> 2).
    let upper = "STRAẞE";
    let upper_chars = patterns.hyphenate(upper, opts);
    let upper_bytes = patterns.hyphenate_bytes(upper, opts);
    assert_eq!(upper_chars, vec![3, 4]);
    assert_eq!(upper_bytes, vec![3, 4]);
    assert!(upper_bytes.iter().all(|&b| upper.is_char_boundary(b)));
    assert_eq!(
        patterns.hyphenate_with_options(upper, '-', opts),
        "STR-A-ẞE"
    );
}

#[test]
fn unicode_expanding_lowercase_char() {
    // 'İ' (U+0130) lowercases to 'i' + '\u{0307}' (2 chars).
    // "i1" places an odd level inside the expansion (between 'i' and '\u{0307}');
    // it must be ignored rather than splitting the original char or panicking,
    // while valid outer boundaries still map to exact original char/byte positions.
    let word = "İSTANBUL";
    let patterns = HyphenPatterns::parse("i1 tan1bul", "").unwrap();
    let opts = HyphenOptions::new(1, 2);
    let chars = patterns.hyphenate(word, opts);
    let bytes = patterns.hyphenate_bytes(word, opts);
    assert_eq!(chars, vec![5]);
    assert_eq!(bytes, vec![6]); // 'İ' is 2 bytes, S(2) T(3) A(4) N(5) -> B starts at 6
    assert!(bytes.iter().all(|&b| word.is_char_boundary(b)));
    assert_eq!(
        patterns.hyphenate_with_options(word, '-', opts),
        "İSTAN-BUL"
    );

    // An expanding uppercase letter in a pattern ("İ1s") also matches cleanly.
    let with_expanding_pat = HyphenPatterns::parse("İ1s tan1bul", "").unwrap();
    assert_eq!(with_expanding_pat.hyphenate(word, opts), vec![1, 5]);
    assert_eq!(with_expanding_pat.hyphenate_bytes(word, opts), vec![2, 6]);
    assert_eq!(
        with_expanding_pat.hyphenate_with_options(word, '-', opts),
        "İ-STAN-BUL"
    );
}

#[test]
fn case_insensitivity_mixed_case_patterns_and_words() {
    let lower = HyphenPatterns::parse(LIANG_SAMPLE_PATTERNS, "").unwrap();
    let upper = HyphenPatterns::parse("HY3PH HE2N HENA4 HEN5AT 1NA N2AT 1TIO 2IO", "").unwrap();
    let opts = HyphenOptions::default();

    for word in ["hyphenation", "Hyphenation", "HYPHENATION", "HyPhEnAtIoN"] {
        assert_eq!(lower.hyphenate(word, opts), vec![2, 6]);
        assert_eq!(upper.hyphenate(word, opts), vec![2, 6]);
    }
}

#[test]
fn empty_inputs_and_whitespace() {
    let empty = HyphenPatterns::parse("", "").unwrap();
    assert_eq!(empty.pattern_count(), 0);
    assert_eq!(empty.exception_count(), 0);
    assert!(empty.hyphenate("", HyphenOptions::default()).is_empty());
    assert!(
        empty
            .hyphenate("hyphenation", HyphenOptions::default())
            .is_empty()
    );

    let ws = HyphenPatterns::parse("   \n\t  ", " \r\n ").unwrap();
    assert_eq!(ws.pattern_count(), 0);
    assert_eq!(ws.exception_count(), 0);

    let patterns = HyphenPatterns::parse(LIANG_SAMPLE_PATTERNS, "").unwrap();
    assert!(patterns.hyphenate("", HyphenOptions::default()).is_empty());
    assert!(patterns.hyphenate("", HyphenOptions::new(0, 0)).is_empty());
    assert_eq!(patterns.hyphenate_with("", '\u{00AD}'), "");
}

#[test]
fn non_alphabetic_words_return_no_breaks() {
    let patterns = HyphenPatterns::parse("a1b1c1d1e1f1g1h", "").unwrap();
    let opts = HyphenOptions::new(1, 1);

    for word in [
        "abc-defg", "abc1defg", "abc defg", "abc'defg", "abcdefg.", "abc_defg", "1234567", "---",
    ] {
        assert!(
            patterns.hyphenate(word, opts).is_empty(),
            "expected no breaks for {word:?}"
        );
        assert_eq!(patterns.hyphenate_with_options(word, '-', opts), word);
    }
}

#[test]
fn soft_hyphen_insertion_and_custom_separator() {
    let patterns = HyphenPatterns::parse(LIANG_SAMPLE_PATTERNS, "").unwrap();
    assert_eq!(
        patterns.hyphenate_with("hyphenation", '\u{00AD}'),
        "hy\u{00AD}phen\u{00AD}ation"
    );
    assert_eq!(patterns.hyphenate_with("hyphenation", '·'), "hy·phen·ation");
    assert_eq!(patterns.hyphenate_with("short", '\u{00AD}'), "short");
}

#[test]
fn edge_boundary_dot_patterns() {
    let patterns = HyphenPatterns::parse(".1ab ab1. .ab1cd.", "").unwrap();
    let opts = HyphenOptions::new(1, 1);

    // .1ab should NOT trigger mid-word in "zzabzz", and index 0 is never a valid break.
    assert!(patterns.hyphenate("zzabzz", opts).is_empty());
    // ab1. should NOT trigger mid-word, and len is never a valid break.
    assert!(patterns.hyphenate("abcd", opts).eq(&vec![2]));
    // .ab1cd. matches only the whole word "abcd".
    assert!(patterns.hyphenate("xabcdx", opts).is_empty());
    assert!(patterns.hyphenate("abcdx", opts).is_empty());
    assert!(patterns.hyphenate("xabcd", opts).is_empty());

    // Verify start-anchored and end-anchored interior breaks work.
    let anchored = HyphenPatterns::parse(".hy3 3ion.", "").unwrap();
    assert_eq!(
        anchored.hyphenate("hyphenation", HyphenOptions::new(1, 1)),
        vec![2, 8]
    );
    assert!(
        anchored
            .hyphenate("zhyzionz", HyphenOptions::new(1, 1))
            .is_empty()
    );
}

#[test]
fn malformed_pattern_digit_runs_rejected() {
    for bad in ["a12b", "12a", "a12", "a00b", "123", "a99"] {
        assert!(
            matches!(
                HyphenPatterns::parse(bad, ""),
                Err(HyphenError::MalformedPattern { .. })
            ),
            "expected MalformedPattern for {bad:?}"
        );
    }
}

#[test]
fn malformed_pattern_empty_or_no_letters_rejected() {
    let mut table = HyphenPatterns::new();
    assert_eq!(table.add_pattern(""), Err(HyphenError::EmptyPattern));

    for bad in [".", "..", "3", ".3.", "0", ".1"] {
        assert!(
            matches!(
                HyphenPatterns::parse(bad, ""),
                Err(HyphenError::MalformedPattern { .. })
            ),
            "expected MalformedPattern for {bad:?}"
        );
    }
}

#[test]
fn malformed_pattern_non_letter_and_interior_dot_rejected() {
    for bad in [
        "a.b", "..a", "a..", "a-b", "a_b", "a%b", "a²b", "a!b", "1.ab", "0.ab", "ab.1", "ab.0",
        ".1a.2", "a/b",
    ] {
        assert!(
            matches!(
                HyphenPatterns::parse(bad, ""),
                Err(HyphenError::MalformedPattern { .. })
            ),
            "expected MalformedPattern for {bad:?}"
        );
    }
}

#[test]
fn malformed_exception_rejected() {
    let mut table = HyphenPatterns::new();
    assert!(matches!(
        table.add_exception(""),
        Err(HyphenError::MalformedException { .. })
    ));

    for bad in ["-", "-abc", "abc-", "a--b", "a1b", "a.b", "a_b", "a!b"] {
        assert!(
            matches!(
                HyphenPatterns::parse("", bad),
                Err(HyphenError::MalformedException { .. })
            ),
            "expected MalformedException for {bad:?}"
        );
    }
}

#[test]
fn duplicate_identical_exception_allowed_conflicting_rejected() {
    let ok = HyphenPatterns::parse("", "ta-ble ta-ble TA-BLE").unwrap();
    assert_eq!(ok.exception_count(), 1);
    assert_eq!(ok.hyphenate("table", HyphenOptions::new(2, 2)), vec![2]);

    assert_eq!(
        HyphenPatterns::parse("", "ta-ble tab-le"),
        Err(HyphenError::ConflictingException {
            word: "table".to_owned()
        })
    );
    assert_eq!(
        HyphenPatterns::parse("", "table ta-ble"),
        Err(HyphenError::ConflictingException {
            word: "table".to_owned()
        })
    );
}

#[test]
fn determinism_pattern_insertion_order() {
    let order_a = "hy3ph he2n hena4 hen5at 1na n2at 1tio 2io hy2ph hy4ph";
    let order_b = "2io 1tio hy4ph n2at 1na hen5at hena4 hy2ph he2n hy3ph";
    let order_c = "hy2ph hena4 hy3ph 2io he2n hy4ph hen5at 1tio n2at 1na";

    let pa = HyphenPatterns::parse(order_a, "").unwrap();
    let pb = HyphenPatterns::parse(order_b, "").unwrap();
    let pc = HyphenPatterns::parse(order_c, "").unwrap();

    // hy2ph, hy3ph, hy4ph share the same skeleton -> max is 4 (even, suppresses break at 2).
    for opts in [
        HyphenOptions::default(),
        HyphenOptions::new(1, 1),
        HyphenOptions::new(2, 2),
        HyphenOptions::new(0, 0),
    ] {
        let ba = pa.hyphenate("hyphenation", opts);
        let bb = pb.hyphenate("hyphenation", opts);
        let bc = pc.hyphenate("hyphenation", opts);
        assert_eq!(ba, bb);
        assert_eq!(bb, bc);
        assert_eq!(ba, vec![6]);
    }
}

#[test]
fn invariants_strictly_increasing_bounds_and_char_boundaries() {
    let patterns =
        HyphenPatterns::parse("a1b b1c c1d d1e e1f f1g g1h hy3ph he2n hen5at 1tio", "").unwrap();
    let words = [
        "abcdefgh",
        "hyphenation",
        "a",
        "ab",
        "",
        "cafébar",
        "straße",
        "İSTANBUL",
    ];
    let opts_list = [
        HyphenOptions::new(0, 0),
        HyphenOptions::new(1, 1),
        HyphenOptions::new(2, 3),
        HyphenOptions::new(4, 4),
        HyphenOptions::new(usize::MAX, 1),
        HyphenOptions::new(1, usize::MAX),
        HyphenOptions::new(usize::MAX, usize::MAX),
    ];

    for word in words {
        let char_len = word.chars().count();
        for opts in opts_list {
            let breaks = patterns.hyphenate(word, opts);
            let bytes = patterns.hyphenate_bytes(word, opts);
            assert_eq!(breaks.len(), bytes.len());
            assert!(breaks.windows(2).all(|w| w[0] < w[1]));
            assert!(bytes.windows(2).all(|w| w[0] < w[1]));
            for &pos in &breaks {
                assert!(pos >= opts.left_min);
                assert!(pos <= char_len - opts.right_min);
                assert!(pos >= 1 && pos < char_len);
            }
            for &b in &bytes {
                assert!(word.is_char_boundary(b));
            }
        }
    }
}

#[test]
fn zero_left_and_right_min_never_breaks_at_word_edges() {
    let patterns = HyphenPatterns::parse(".1ab1.", "").unwrap();
    let breaks = patterns.hyphenate("ab", HyphenOptions::new(0, 0));
    assert!(breaks.is_empty());
    assert_eq!(
        patterns.hyphenate_with_options("ab", '\u{00AD}', HyphenOptions::new(0, 0)),
        "ab"
    );
}

#[test]
fn pattern_and_exception_counts_and_max_overlap() {
    let patterns = HyphenPatterns::parse("a0b a1b a2b a3b a8b a9b", "alpha-bet al-pha-bet").err();
    assert_eq!(
        patterns,
        Some(HyphenError::ConflictingException {
            word: "alphabet".to_owned()
        })
    );

    let table = HyphenPatterns::parse("a0b a1b a2b a3b", "ab-cd").unwrap();
    assert_eq!(table.pattern_count(), 1);
    assert_eq!(table.exception_count(), 1);
    // Max level is 3 (odd) -> break between 'a' and 'b'.
    assert_eq!(table.hyphenate("ab", HyphenOptions::new(1, 1)), vec![1]);

    let even_wins = HyphenPatterns::parse("a0b a1b a2b a3b a8b", "").unwrap();
    assert!(
        even_wins
            .hyphenate("ab", HyphenOptions::new(1, 1))
            .is_empty()
    );

    let nine_wins = HyphenPatterns::parse("a0b a1b a2b a3b a8b a9b", "").unwrap();
    assert_eq!(nine_wins.hyphenate("ab", HyphenOptions::new(1, 1)), vec![1]);
}

#[test]
fn hyphenate_bytes_matches_char_indices_for_multibyte_script() {
    let word = "αβγδεζηθ"; // Greek lowercase letters, 2 bytes each in UTF-8
    let patterns = HyphenPatterns::parse("β1γ ε1ζ", "").unwrap();
    let opts = HyphenOptions::new(2, 2);

    let char_breaks = patterns.hyphenate(word, opts);
    let byte_breaks = patterns.hyphenate_bytes(word, opts);
    let expected_bytes: Vec<usize> = char_breaks
        .iter()
        .map(|&ci| word.char_indices().nth(ci).unwrap().0)
        .collect();

    assert_eq!(char_breaks, vec![2, 5]);
    assert_eq!(byte_breaks, vec![4, 10]);
    assert_eq!(byte_breaks, expected_bytes);
}
