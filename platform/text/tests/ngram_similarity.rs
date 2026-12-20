use text::ngram_similarity::{
    MAX_N, NgramError, NgramProfile, cosine, dice, jaccard, similarity_str,
};

#[test]
fn night_vs_nacht_unpadded_bigram_dice() {
    let a = NgramProfile::new("night", 2, false).unwrap();
    let b = NgramProfile::new("nacht", 2, false).unwrap();
    assert_eq!(a.total(), 4);
    assert_eq!(b.total(), 4);
    // Only "ht" is shared: 2 * 1 / (4 + 4) = 0.25.
    assert!((dice(&a, &b) - 0.25).abs() < 1e-12);
}

#[test]
fn identical_strings_give_one_on_all_metrics() {
    for &pad in &[false, true] {
        for &n in &[1, 2, 3, 4] {
            let a = NgramProfile::new("broadsword", n, pad).unwrap();
            let b = NgramProfile::new("broadsword", n, pad).unwrap();
            assert!((dice(&a, &b) - 1.0).abs() < 1e-12);
            assert!((jaccard(&a, &b) - 1.0).abs() < 1e-12);
            assert!((cosine(&a, &b) - 1.0).abs() < 1e-12);
        }
    }
}

#[test]
fn disjoint_strings_give_zero() {
    let a = NgramProfile::new("abc", 2, false).unwrap();
    let b = NgramProfile::new("xyz", 2, false).unwrap();
    assert_eq!(dice(&a, &b), 0.0);
    assert_eq!(jaccard(&a, &b), 0.0);
    assert_eq!(cosine(&a, &b), 0.0);
}

#[test]
fn metrics_are_symmetric() {
    let pairs = [
        ("night", "nacht"),
        ("kitten", "sitting"),
        ("hello world", "world hello"),
        ("aaaa", "aa"),
        ("café", "cafe"),
    ];
    for (s1, s2) in pairs {
        for &pad in &[false, true] {
            let a = NgramProfile::new(s1, 2, pad).unwrap();
            let b = NgramProfile::new(s2, 2, pad).unwrap();
            assert_eq!(dice(&a, &b), dice(&b, &a));
            assert_eq!(jaccard(&a, &b), jaccard(&b, &a));
            assert_eq!(cosine(&a, &b), cosine(&b, &a));
        }
    }
}

#[test]
fn jaccard_less_than_or_equal_to_dice() {
    let pairs = [
        ("night", "nacht"),
        ("kitten", "sitting"),
        ("aaaa", "aa"),
        ("abcdef", "abcxyz"),
        ("same", "same"),
        ("abc", "def"),
        ("", ""),
        ("", "abc"),
    ];
    for (s1, s2) in pairs {
        for &pad in &[false, true] {
            let a = NgramProfile::new(s1, 2, pad).unwrap();
            let b = NgramProfile::new(s2, 2, pad).unwrap();
            assert!(
                jaccard(&a, &b) <= dice(&a, &b) + 1e-15,
                "expected jaccard <= dice for ({s1:?}, {s2:?}), pad={pad}"
            );
        }
    }
}

#[test]
fn padded_bigrams_of_ab() {
    let p = NgramProfile::new("ab", 2, true).unwrap();
    let grams: Vec<(&str, u32)> = p.iter().collect();
    assert_eq!(grams, vec![("\u{0002}a", 1), ("ab", 1), ("b\u{0003}", 1)]);
    assert_eq!(p.len(), 3);
    assert_eq!(p.total(), 3);
}

#[test]
fn multiset_counts_for_aaaa() {
    let p = NgramProfile::new("aaaa", 2, false).unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p.total(), 3);
    assert_eq!(p.count("aa"), 3);
}

#[test]
fn multiset_dice_and_jaccard_respect_multiplicities() {
    let a = NgramProfile::new("aaaa", 2, false).unwrap(); // {aa: 3}
    let b = NgramProfile::new("aa", 2, false).unwrap(); // {aa: 1}
    // Multiset: Σmin = 1, Σmax = 3, |a| + |b| = 4.
    assert!((dice(&a, &b) - 0.5).abs() < 1e-12);
    assert!((jaccard(&a, &b) - (1.0 / 3.0)).abs() < 1e-12);
    // Cosine of collinear vectors [3] and [1] is 1.0.
    assert!((cosine(&a, &b) - 1.0).abs() < 1e-12);
}

#[test]
fn short_text_unpadded_is_empty() {
    let p = NgramProfile::new("ab", 3, false).unwrap();
    assert!(p.is_empty());
    assert_eq!(p.len(), 0);
    assert_eq!(p.total(), 0);
    assert_eq!(p.iter().count(), 0);
}

#[test]
fn empty_vs_empty_is_one() {
    let a = NgramProfile::new("", 2, false).unwrap();
    let b = NgramProfile::new("", 2, false).unwrap();
    assert!(a.is_empty());
    assert_eq!(dice(&a, &b), 1.0);
    assert_eq!(jaccard(&a, &b), 1.0);
    assert_eq!(cosine(&a, &b), 1.0);
}

#[test]
fn empty_vs_non_empty_is_zero() {
    let empty = NgramProfile::new("", 2, false).unwrap();
    let non_empty = NgramProfile::new("hello", 2, false).unwrap();
    assert_eq!(dice(&empty, &non_empty), 0.0);
    assert_eq!(jaccard(&empty, &non_empty), 0.0);
    assert_eq!(cosine(&empty, &non_empty), 0.0);

    assert_eq!(dice(&non_empty, &empty), 0.0);
    assert_eq!(jaccard(&non_empty, &empty), 0.0);
    assert_eq!(cosine(&non_empty, &empty), 0.0);
}

#[test]
fn different_n_returns_zero() {
    let a = NgramProfile::new("hello", 2, false).unwrap();
    let b = NgramProfile::new("hello", 3, false).unwrap();
    assert_eq!(a.n(), 2);
    assert_eq!(b.n(), 3);
    assert_eq!(dice(&a, &b), 0.0);
    assert_eq!(jaccard(&a, &b), 0.0);
    assert_eq!(cosine(&a, &b), 0.0);

    // Even when both profiles are empty, mismatched n returns 0.0.
    let e2 = NgramProfile::new("", 2, false).unwrap();
    let e3 = NgramProfile::new("", 3, false).unwrap();
    assert_eq!(dice(&e2, &e3), 0.0);
    assert_eq!(jaccard(&e2, &e3), 0.0);
    assert_eq!(cosine(&e2, &e3), 0.0);
}

#[test]
fn zero_n_is_rejected() {
    assert_eq!(NgramProfile::new("abc", 0, false), Err(NgramError::ZeroN));
    assert_eq!(NgramProfile::new("abc", 0, true), Err(NgramError::ZeroN));
    assert_eq!(similarity_str("a", "b", 0), Err(NgramError::ZeroN));
}

#[test]
fn n_seventeen_is_rejected() {
    assert_eq!(MAX_N, 16);
    assert_eq!(
        NgramProfile::new("abc", 17, false),
        Err(NgramError::NTooLarge { n: 17, max: MAX_N })
    );
    assert_eq!(
        similarity_str("a", "b", 17),
        Err(NgramError::NTooLarge { n: 17, max: MAX_N })
    );
}

#[test]
fn max_n_and_n_one_are_accepted() {
    let text = "abcdefghijklmnop"; // 16 chars
    let p16 = NgramProfile::new(text, MAX_N, false).unwrap();
    assert_eq!(p16.len(), 1);
    assert_eq!(p16.total(), 1);
    assert_eq!(p16.count(text), 1);

    let p1 = NgramProfile::new("ab", 1, true).unwrap();
    assert_eq!(p1.iter().collect::<Vec<_>>(), vec![("a", 1), ("b", 1)]);
}

#[test]
fn unicode_cafe_counted_per_char_without_panic() {
    let accented = NgramProfile::new("café", 2, false).unwrap();
    let plain = NgramProfile::new("cafe", 2, false).unwrap();
    assert_eq!(accented.total(), 3);
    assert_eq!(plain.total(), 3);
    assert_eq!(
        accented.iter().collect::<Vec<_>>(),
        vec![("af", 1), ("ca", 1), ("fé", 1)]
    );
    assert_eq!(
        plain.iter().collect::<Vec<_>>(),
        vec![("af", 1), ("ca", 1), ("fe", 1)]
    );
    // "ca" and "af" shared: 2 * 2 / (3 + 3) = 2/3.
    assert!((dice(&accented, &plain) - (2.0 / 3.0)).abs() < 1e-12);
}

#[test]
fn emoji_and_cjk_input() {
    let emoji = NgramProfile::new("😀😁😂", 2, false).unwrap();
    assert_eq!(emoji.total(), 2);
    assert_eq!(emoji.count("😀😁"), 1);
    assert_eq!(emoji.count("😁😂"), 1);

    let cjk_a = NgramProfile::new("日本語テスト", 2, false).unwrap();
    let cjk_b = NgramProfile::new("日本語データ", 2, false).unwrap();
    assert_eq!(cjk_a.total(), 5);
    assert_eq!(cjk_b.total(), 5);
    // "日本" and "本語" shared: 2 * 2 / (5 + 5) = 0.4.
    assert!((dice(&cjk_a, &cjk_b) - 0.4).abs() < 1e-12);
}

#[test]
fn cosine_of_identical_within_tolerance() {
    let p = NgramProfile::new("the quick brown fox jumps over the lazy dog", 3, true).unwrap();
    let c = cosine(&p, &p);
    assert!((c - 1.0).abs() <= 1e-12, "cosine was {c}");
}

#[test]
fn iter_is_sorted() {
    let p = NgramProfile::new("zyxwvutsrqponmlkjihgfedcba", 2, false).unwrap();
    let keys: Vec<&str> = p.iter().map(|(k, _)| k).collect();
    let mut expected = keys.clone();
    expected.sort();
    assert_eq!(keys, expected);
    assert!(keys.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn count_of_absent_gram_is_zero() {
    let p = NgramProfile::new("hello", 2, false).unwrap();
    assert_eq!(p.count("zz"), 0);
    assert_eq!(p.count(""), 0);
    assert_eq!(p.count("hello"), 0);
}

#[test]
fn similarity_str_matches_manual_padded_dice() {
    let a = "night";
    let b = "nacht";
    for n in [1, 2, 3, 4] {
        let manual = dice(
            &NgramProfile::new(a, n, true).unwrap(),
            &NgramProfile::new(b, n, true).unwrap(),
        );
        let conv = similarity_str(a, b, n).unwrap();
        assert_eq!(conv, manual);
    }
}

#[test]
fn substring_has_positive_similarity() {
    let full = NgramProfile::new("functional programming", 3, true).unwrap();
    let sub = NgramProfile::new("program", 3, true).unwrap();
    assert!(dice(&full, &sub) > 0.0);
    assert!(jaccard(&full, &sub) > 0.0);
    assert!(cosine(&full, &sub) > 0.0);
}

#[test]
fn determinism_across_repeated_runs() {
    let text = "deterministic n-gram profile: αβγδ😀日本語";
    let baseline = NgramProfile::new(text, 2, true).unwrap();
    let baseline_items: Vec<(&str, u32)> = baseline.iter().collect();

    for _ in 0..10 {
        let current = NgramProfile::new(text, 2, true).unwrap();
        let current_items: Vec<(&str, u32)> = current.iter().collect();
        assert_eq!(current, baseline);
        assert_eq!(current_items, baseline_items);
        assert_eq!(dice(&baseline, &current), 1.0);
        assert_eq!(jaccard(&baseline, &current), 1.0);
        assert_eq!(cosine(&baseline, &current), 1.0);
    }
}

#[test]
fn case_is_preserved() {
    let upper = NgramProfile::new("ABC", 2, false).unwrap();
    let lower = NgramProfile::new("abc", 2, false).unwrap();
    assert_eq!(dice(&upper, &lower), 0.0);
    assert_eq!(jaccard(&upper, &lower), 0.0);
    assert_eq!(cosine(&upper, &lower), 0.0);
}

#[test]
fn padded_empty_strings_and_error_display() {
    assert_eq!(similarity_str("", "", 2).unwrap(), 1.0);
    assert_eq!(similarity_str("", "abc", 2).unwrap(), 0.0);

    let err_zero = NgramError::ZeroN;
    let err_large = NgramError::NTooLarge { n: 17, max: MAX_N };
    let err_overflow = NgramError::CountOverflow;
    assert!(!err_zero.to_string().is_empty());
    assert!(err_large.to_string().contains("17"));
    assert!(err_large.to_string().contains("16"));
    assert!(!err_overflow.to_string().is_empty());
}
