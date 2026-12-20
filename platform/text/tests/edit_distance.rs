use std::collections::HashSet;

use text::edit_distance::{
    EditError, EditOp, MAX_EDIT_SCRIPT_LEN, bounded_levenshtein, edit_script, levenshtein,
    normalized_similarity, osa_distance,
};

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_string(&mut self, alphabet: &[char], max_len: usize) -> String {
        let len = (self.next_u64() as usize) % (max_len + 1);
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            let idx = (self.next_u64() as usize) % alphabet.len();
            s.push(alphabet[idx]);
        }
        s
    }
}

fn apply_script(a: &str, ops: &[EditOp]) -> String {
    let mut src = a.chars();
    let mut out = String::new();
    for &op in ops {
        match op {
            EditOp::Keep(c) => {
                assert_eq!(src.next(), Some(c), "Keep mismatch");
                out.push(c);
            }
            EditOp::Delete(c) => {
                assert_eq!(src.next(), Some(c), "Delete mismatch");
            }
            EditOp::Insert(c) => {
                out.push(c);
            }
            EditOp::Substitute(from, to) => {
                assert_eq!(src.next(), Some(from), "Substitute source mismatch");
                out.push(to);
            }
        }
    }
    assert_eq!(src.next(), None, "unconsumed source characters");
    out
}

fn script_cost(ops: &[EditOp]) -> usize {
    ops.iter()
        .filter(|op| !matches!(op, EditOp::Keep(_)))
        .count()
}

#[test]
fn classic_kitten_sitting() {
    assert_eq!(levenshtein("kitten", "sitting"), 3);
    assert_eq!(osa_distance("kitten", "sitting"), 3);
    assert_eq!(bounded_levenshtein("kitten", "sitting", 3), Some(3));
    assert_eq!(bounded_levenshtein("kitten", "sitting", 2), None);
    let ops = edit_script("kitten", "sitting").expect("short inputs");
    assert_eq!(script_cost(&ops), 3);
    assert_eq!(apply_script("kitten", &ops), "sitting");
}

#[test]
fn classic_flaw_lawn() {
    assert_eq!(levenshtein("flaw", "lawn"), 2);
    assert_eq!(osa_distance("flaw", "lawn"), 2);
    assert_eq!(bounded_levenshtein("flaw", "lawn", 2), Some(2));
    assert_eq!(bounded_levenshtein("flaw", "lawn", 1), None);
    let ops = edit_script("flaw", "lawn").expect("short inputs");
    assert_eq!(script_cost(&ops), 2);
    assert_eq!(apply_script("flaw", &ops), "lawn");
}

#[test]
fn osa_transposition_vs_levenshtein() {
    assert_eq!(osa_distance("ca", "ac"), 1);
    assert_eq!(levenshtein("ca", "ac"), 2);
    assert_eq!(osa_distance("ab", "ba"), 1);
    assert_eq!(levenshtein("ab", "ba"), 2);
    assert_eq!(osa_distance("teh", "the"), 1);
    assert_eq!(levenshtein("teh", "the"), 2);
}

#[test]
fn osa_restricted_no_double_edit() {
    // True Damerau-Levenshtein("ca", "abc") == 2 (ca -> ac -> abc),
    // while Optimal String Alignment forbids editing the transposed pair again, giving 3.
    assert_eq!(osa_distance("ca", "abc"), 3);
    assert_eq!(osa_distance("abc", "ca"), 3);
}

#[test]
fn osa_multiple_and_multibyte_transpositions() {
    assert_eq!(osa_distance("abcd", "badc"), 2);
    // Delete 'a', keep 'b', substitute 'c'->'a', keep 'd', insert 'c' = 3.
    assert_eq!(levenshtein("abcd", "badc"), 3);
    assert_eq!(osa_distance("é😀", "😀é"), 1);
    assert_eq!(levenshtein("é😀", "😀é"), 2);
    assert_eq!(osa_distance("日本語", "日語本"), 1);
    assert_eq!(levenshtein("日本語", "日語本"), 2);
}

#[test]
fn empty_strings_all_functions() {
    assert_eq!(levenshtein("", ""), 0);
    assert_eq!(osa_distance("", ""), 0);
    assert_eq!(bounded_levenshtein("", "", 0), Some(0));
    assert_eq!(normalized_similarity("", ""), 1.0);
    assert_eq!(edit_script("", "").unwrap(), Vec::new());

    assert_eq!(levenshtein("", "hello"), 5);
    assert_eq!(levenshtein("hello", ""), 5);
    assert_eq!(osa_distance("", "é😀"), 2);
    assert_eq!(osa_distance("é😀", ""), 2);
    assert_eq!(bounded_levenshtein("", "abc", 3), Some(3));
    assert_eq!(bounded_levenshtein("abc", "", 2), None);
    assert_eq!(normalized_similarity("", "abc"), 0.0);
    assert_eq!(normalized_similarity("abc", ""), 0.0);

    let ins = edit_script("", "ab").unwrap();
    assert_eq!(ins, vec![EditOp::Insert('a'), EditOp::Insert('b')]);
    assert_eq!(apply_script("", &ins), "ab");

    let del = edit_script("ab", "").unwrap();
    assert_eq!(del, vec![EditOp::Delete('a'), EditOp::Delete('b')]);
    assert_eq!(apply_script("ab", &del), "");
}

#[test]
fn identity_all_functions() {
    let samples = [
        "",
        "a",
        "kitten",
        "café",
        "🚀🔥✨",
        "مرحبا",
        "same prefix suffix",
    ];
    for s in samples {
        assert_eq!(levenshtein(s, s), 0);
        assert_eq!(osa_distance(s, s), 0);
        assert_eq!(bounded_levenshtein(s, s, 0), Some(0));
        assert_eq!(normalized_similarity(s, s), 1.0);
        let ops = edit_script(s, s).unwrap();
        assert!(ops.iter().all(|op| matches!(op, EditOp::Keep(_))));
        assert_eq!(script_cost(&ops), 0);
        assert_eq!(apply_script(s, &ops), s);
    }
}

#[test]
fn symmetry_all_distance_functions() {
    let pairs = [
        ("kitten", "sitting"),
        ("flaw", "lawn"),
        ("ca", "ac"),
        ("ca", "abc"),
        ("short", "a much longer string"),
        ("café", "cafe"),
        ("😀a😁", "😁b😀c"),
        ("", "日本語"),
    ];
    for (a, b) in pairs {
        let l_ab = levenshtein(a, b);
        let l_ba = levenshtein(b, a);
        assert_eq!(l_ab, l_ba, "levenshtein symmetry failed for {a:?}/{b:?}");
        assert_eq!(osa_distance(a, b), osa_distance(b, a));
        assert_eq!(normalized_similarity(a, b), normalized_similarity(b, a));
        for max in 0..=(l_ab + 2) {
            assert_eq!(
                bounded_levenshtein(a, b, max),
                bounded_levenshtein(b, a, max),
                "bounded symmetry failed for {a:?}/{b:?} max={max}"
            );
        }
    }
}

#[test]
fn triangle_inequality_seeded_random() {
    let mut rng = Rng(0x2415_DEAD_BEEF_CAFE);
    let alphabet = ['a', 'b', 'c', 'd', 'é', '😀'];
    for _ in 0..200 {
        let x = rng.next_string(&alphabet, 14);
        let y = rng.next_string(&alphabet, 14);
        let z = rng.next_string(&alphabet, 14);
        let dxy = levenshtein(&x, &y);
        let dyz = levenshtein(&y, &z);
        let dxz = levenshtein(&x, &z);
        assert!(
            dxz <= dxy + dyz,
            "triangle inequality failed: d({x:?},{z:?})={dxz} > d({x:?},{y:?})={dxy} + d({y:?},{z:?})={dyz}"
        );
    }
}

#[test]
fn bounded_agrees_with_unbounded_seeded_random() {
    let mut rng = Rng(0x1337_C0DE_5EED_0001);
    let alphabet = ['a', 'b', 'c', 'é', '中'];
    for _ in 0..150 {
        let a = rng.next_string(&alphabet, 18);
        let b = rng.next_string(&alphabet, 18);
        let expected = levenshtein(&a, &b);
        for max in 0..=(expected + 2) {
            let got = bounded_levenshtein(&a, &b, max);
            if expected <= max {
                assert_eq!(got, Some(expected), "a={a:?} b={b:?} max={max}");
            } else {
                assert_eq!(got, None, "a={a:?} b={b:?} max={max}");
            }
        }
    }
}

#[test]
fn bounded_extreme_max_values() {
    assert_eq!(bounded_levenshtein("abc", "xyz", usize::MAX), Some(3));
    assert_eq!(bounded_levenshtein("abc", "abc", usize::MAX), Some(0));
    assert_eq!(bounded_levenshtein("abc", "abd", 0), None);
    assert_eq!(bounded_levenshtein("a", "abcdef", 4), None);
    assert_eq!(bounded_levenshtein("a", "abcdef", 5), Some(5));
}

#[test]
fn bounded_early_exit_length_diff() {
    assert_eq!(bounded_levenshtein("a", "abcdefghij", 8), None);
    assert_eq!(bounded_levenshtein("abcdefghij", "a", 8), None);
    assert_eq!(bounded_levenshtein("a", "abcdefghij", 9), Some(9));
    assert_eq!(bounded_levenshtein("abcdefghij", "a", 9), Some(9));
}

#[test]
fn multibyte_and_emoji_counted_as_single_chars() {
    assert_eq!(levenshtein("é", "e"), 1);
    assert_eq!(levenshtein("café", "cafe"), 1);
    assert_eq!(levenshtein("😀", "😁"), 1);
    assert_eq!(levenshtein("a😀b", "a🚀b"), 1);
    assert_eq!(levenshtein("日本語", "日本国"), 1);
    assert_eq!(levenshtein("مرحبا", "مرحبي"), 1);
    assert_eq!(osa_distance("é", "e"), 1);
    assert_eq!(osa_distance("😀", "😁"), 1);
    assert_eq!(bounded_levenshtein("😀", "😁", 1), Some(1));
    assert_eq!(bounded_levenshtein("😀", "😁", 0), None);
}

#[test]
fn decomposed_vs_precomposed_code_points() {
    // U+0065 U+0301 (2 scalar values) vs U+00E9 (1 scalar value)
    let decomposed = "e\u{0301}";
    let precomposed = "\u{00E9}";
    assert_eq!(decomposed.chars().count(), 2);
    assert_eq!(precomposed.chars().count(), 1);
    assert_eq!(levenshtein(decomposed, precomposed), 2);
    let ops = edit_script(decomposed, precomposed).unwrap();
    assert_eq!(script_cost(&ops), 2);
    assert_eq!(apply_script(decomposed, &ops), precomposed);
}

#[test]
fn common_prefix_suffix_overlapping_repeats() {
    assert_eq!(levenshtein("aaa", "aa"), 1);
    assert_eq!(levenshtein("aa", "aaa"), 1);
    assert_eq!(levenshtein("aaaa", "aa"), 2);
    assert_eq!(levenshtein("aba", "aa"), 1);
    assert_eq!(levenshtein("prefix_X_suffix", "prefix_Y_suffix"), 1);
    assert_eq!(osa_distance("prefix_ab_suffix", "prefix_ba_suffix"), 1);
    assert_eq!(
        bounded_levenshtein("prefix_ab_suffix", "prefix_ba_suffix", 1),
        None
    );
    assert_eq!(
        bounded_levenshtein("prefix_ab_suffix", "prefix_ba_suffix", 2),
        Some(2)
    );
}

#[test]
fn edit_script_round_trip_and_cost_seeded_random() {
    let mut rng = Rng(0xABCD_EF01_2345_6789);
    let alphabet = ['a', 'b', 'c', 'd', 'é', '日', '😀'];
    for _ in 0..150 {
        let a = rng.next_string(&alphabet, 24);
        let b = rng.next_string(&alphabet, 24);
        let ops = edit_script(&a, &b).expect("within cap");
        assert_eq!(
            apply_script(&a, &ops),
            b,
            "round-trip failed for {a:?} -> {b:?}"
        );
        assert_eq!(
            script_cost(&ops),
            levenshtein(&a, &b),
            "script cost mismatch for {a:?} -> {b:?}"
        );
    }
}

#[test]
fn edit_script_deterministic_tie_breaking_keep_first() {
    // "aa" -> "a": Keep('a'), Delete('a') beats Delete('a'), Keep('a').
    assert_eq!(
        edit_script("aa", "a").unwrap(),
        vec![EditOp::Keep('a'), EditOp::Delete('a')]
    );
    // "a" -> "aa": Keep('a'), Insert('a') beats Insert('a'), Keep('a').
    assert_eq!(
        edit_script("a", "aa").unwrap(),
        vec![EditOp::Keep('a'), EditOp::Insert('a')]
    );
}

#[test]
fn edit_script_deterministic_tie_breaking_sub_over_del_ins() {
    // "ab" -> "ba" has optimal cost 2:
    // Substitute('a','b'), Substitute('b','a') ties with Delete/Keep/Insert and Insert/Keep/Delete.
    // Tie-break must prefer Substitute over Delete and Insert.
    assert_eq!(
        edit_script("ab", "ba").unwrap(),
        vec![EditOp::Substitute('a', 'b'), EditOp::Substitute('b', 'a')]
    );
}

#[test]
fn edit_script_deterministic_tie_breaking_delete_over_insert() {
    // For "bab" -> "aba":
    //   - Substitute('b', 'a') + dist("ab", "ba") = 1 + 2 = 3 (suboptimal)
    //   - Delete('b') + dist("ab", "aba") = 1 + 1 = 2 (optimal)
    //   - Insert('a') + dist("bab", "ba") = 1 + 1 = 2 (optimal)
    // Tie-break must prefer Delete over Insert.
    let ops1 = edit_script("bab", "aba").unwrap();
    let ops2 = edit_script("bab", "aba").unwrap();
    assert_eq!(ops1, ops2);
    assert_eq!(
        ops1,
        vec![
            EditOp::Delete('b'),
            EditOp::Keep('a'),
            EditOp::Keep('b'),
            EditOp::Insert('a'),
        ]
    );
    assert_eq!(apply_script("bab", &ops1), "aba");
    assert_eq!(script_cost(&ops1), 2);
}

#[test]
fn edit_script_kitten_sitting_exact_ops() {
    let ops = edit_script("kitten", "sitting").unwrap();
    assert_eq!(
        ops,
        vec![
            EditOp::Substitute('k', 's'),
            EditOp::Keep('i'),
            EditOp::Keep('t'),
            EditOp::Keep('t'),
            EditOp::Substitute('e', 'i'),
            EditOp::Keep('n'),
            EditOp::Insert('g'),
        ]
    );
}

#[test]
fn edit_script_multibyte_round_trip() {
    let a = "héllo 🌍世界";
    let b = "hèllo 🚀世";
    let ops = edit_script(a, b).unwrap();
    assert_eq!(apply_script(a, &ops), b);
    assert_eq!(script_cost(&ops), levenshtein(a, b));
}

#[test]
fn edit_script_too_long_rejected() {
    let over = "a".repeat(MAX_EDIT_SCRIPT_LEN + 1);
    let ok = "a".repeat(MAX_EDIT_SCRIPT_LEN);

    assert_eq!(
        edit_script(&over, "short"),
        Err(EditError::TooLong {
            max_len: MAX_EDIT_SCRIPT_LEN
        })
    );
    assert_eq!(
        edit_script("short", &over),
        Err(EditError::TooLong {
            max_len: MAX_EDIT_SCRIPT_LEN
        })
    );
    // Cap is enforced on original lengths even when inputs are identical.
    assert_eq!(
        edit_script(&over, &over),
        Err(EditError::TooLong {
            max_len: MAX_EDIT_SCRIPT_LEN
        })
    );
    // Exact boundary succeeds.
    let exact = edit_script(&ok, &ok).expect("exact cap should succeed");
    assert_eq!(exact.len(), MAX_EDIT_SCRIPT_LEN);
    assert_eq!(script_cost(&exact), 0);
}

#[test]
fn edit_script_too_long_counts_chars_not_bytes() {
    // 4096 emoji occupy 16384 UTF-8 bytes, but only 4096 Unicode scalar values.
    let exactly_cap: String = std::iter::repeat_n('😀', MAX_EDIT_SCRIPT_LEN).collect();
    assert_eq!(exactly_cap.len(), MAX_EDIT_SCRIPT_LEN * 4);
    let ops = edit_script(&exactly_cap, &exactly_cap).expect("4096 chars must be accepted");
    assert_eq!(ops.len(), MAX_EDIT_SCRIPT_LEN);

    let one_over: String = std::iter::repeat_n('😀', MAX_EDIT_SCRIPT_LEN + 1).collect();
    assert_eq!(
        edit_script(&one_over, "😀"),
        Err(EditError::TooLong {
            max_len: MAX_EDIT_SCRIPT_LEN
        })
    );
}

#[test]
fn normalized_similarity_bounds_and_exact_values() {
    assert_eq!(normalized_similarity("", ""), 1.0);
    assert_eq!(normalized_similarity("abc", "abc"), 1.0);
    assert_eq!(normalized_similarity("abc", "xyz"), 0.0);
    // Uses original max length (3), not stripped middle length (1).
    let s = normalized_similarity("abc", "abd");
    assert!((s - (2.0 / 3.0)).abs() < 1e-12);

    let mut rng = Rng(0x9876_5432_10FE_DCBA);
    let alphabet = ['a', 'b', 'c', 'é', '😀'];
    for _ in 0..150 {
        let a = rng.next_string(&alphabet, 16);
        let b = rng.next_string(&alphabet, 16);
        let sim = normalized_similarity(&a, &b);
        assert!(sim.is_finite());
        assert!((0.0..=1.0).contains(&sim), "similarity {sim} out of [0,1]");
    }
}

#[test]
fn asymmetric_lengths_agree_both_orders() {
    let short = "xy";
    let long = "axbyczdwexfyg";
    assert_eq!(levenshtein(short, long), levenshtein(long, short));
    assert_eq!(osa_distance(short, long), osa_distance(long, short));
    assert_eq!(
        bounded_levenshtein(short, long, 11),
        bounded_levenshtein(long, short, 11)
    );
    assert_eq!(levenshtein(short, long), 11);
}

#[test]
fn osa_empty_and_single_char_edges() {
    assert_eq!(osa_distance("a", "a"), 0);
    assert_eq!(osa_distance("a", "b"), 1);
    assert_eq!(osa_distance("a", ""), 1);
    assert_eq!(osa_distance("", "a"), 1);
    assert_eq!(osa_distance("aa", "a"), 1);
    assert_eq!(osa_distance("a", "aa"), 1);
}

#[test]
fn edit_error_and_edit_op_traits() {
    let err = EditError::TooLong {
        max_len: MAX_EDIT_SCRIPT_LEN,
    };
    let msg = err.to_string();
    assert!(msg.contains("4096"), "unexpected Display: {msg}");
    let _as_std_err: &dyn std::error::Error = &err;

    let mut set = HashSet::new();
    set.insert(EditOp::Keep('a'));
    set.insert(EditOp::Insert('b'));
    set.insert(EditOp::Delete('c'));
    set.insert(EditOp::Substitute('d', 'e'));
    assert_eq!(set.len(), 4);
}
