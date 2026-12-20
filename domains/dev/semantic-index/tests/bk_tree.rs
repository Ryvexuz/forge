//! Tests for `semantic_index::bk_tree`.

use semantic_index::bk_tree::{BkError, BkTree, MAX_WORD_CHARS, Match, levenshtein};

/// Deterministic LCG (Numerical Recipes constants).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: u64) -> usize {
        usize::try_from(self.next() % n).expect("fits in usize")
    }
}

/// Distinct snake_case-ish words over a small alphabet so many lie within a
/// few edits of each other.
fn corpus(seed: u64, n: usize) -> Vec<String> {
    const ALPHABET: &[u8] = b"abcdeis_";
    let mut rng = Lcg(seed);
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    while out.len() < n {
        let len = 3 + rng.below(7);
        let word: String = (0..len)
            .map(|_| char::from(ALPHABET[rng.below(ALPHABET.len() as u64)]))
            .collect();
        if seen.insert(word.clone()) {
            out.push(word);
        }
    }
    out
}

fn queries(seed: u64, n: usize) -> Vec<String> {
    let mut q = corpus(seed, n);
    q.push(String::new());
    q
}

fn build(words: &[String]) -> BkTree {
    let mut tree = BkTree::new();
    for w in words {
        assert_eq!(tree.insert(w), Ok(true), "insert {w}");
    }
    tree
}

fn brute_search(words: &[String], query: &str, t: usize) -> Vec<Match> {
    let mut out: Vec<Match> = words
        .iter()
        .map(|w| Match {
            distance: levenshtein(query, w),
            word: w.clone(),
        })
        .filter(|m| m.distance <= t)
        .collect();
    out.sort();
    out
}

fn brute_nearest(words: &[String], query: &str, k: usize) -> Vec<Match> {
    let mut out = brute_search(words, query, usize::MAX);
    out.truncate(k);
    out
}

fn words_of(matches: &[Match]) -> Vec<&str> {
    matches.iter().map(|m| m.word.as_str()).collect()
}

// ---- levenshtein -----------------------------------------------------------

#[test]
fn levenshtein_identity_is_zero() {
    for w in ["", "a", "kitten", "snake_case", "café", "日本語"] {
        assert_eq!(levenshtein(w, w), 0, "{w}");
    }
}

#[test]
fn levenshtein_against_empty_is_char_len() {
    assert_eq!(levenshtein("", "abc"), 3);
    assert_eq!(levenshtein("abcd", ""), 4);
    assert_eq!(levenshtein("", "café"), 4);
}

#[test]
fn levenshtein_classic_examples() {
    assert_eq!(levenshtein("kitten", "sitting"), 3);
    assert_eq!(levenshtein("flaw", "lawn"), 2);
    assert_eq!(levenshtein("saturday", "sunday"), 3);
    assert_eq!(levenshtein("abc", "xyz"), 3);
}

#[test]
fn levenshtein_counts_unicode_scalars() {
    assert_eq!(levenshtein("café", "cafe"), 1);
    assert_eq!(levenshtein("日本語", "日本"), 1);
    assert_eq!(levenshtein("naïve", "naive"), 1);
}

#[test]
fn levenshtein_is_symmetric() {
    let words = corpus(7, 60);
    for a in &words {
        for b in &words {
            assert_eq!(levenshtein(a, b), levenshtein(b, a), "{a} {b}");
        }
    }
}

#[test]
fn levenshtein_satisfies_triangle_inequality() {
    let words = corpus(11, 40);
    for a in &words {
        for b in &words {
            for c in &words {
                assert!(
                    levenshtein(a, c) <= levenshtein(a, b) + levenshtein(b, c),
                    "{a} {b} {c}"
                );
            }
        }
    }
}

#[test]
fn levenshtein_is_bounded_by_lengths() {
    let words = corpus(13, 60);
    for a in &words {
        for b in &words {
            let (la, lb) = (a.chars().count(), b.chars().count());
            let d = levenshtein(a, b);
            assert!(d >= la.abs_diff(lb), "{a} {b}");
            assert!(d <= la.max(lb), "{a} {b}");
        }
    }
}

// ---- insert / len / contains -----------------------------------------------

#[test]
fn new_tree_is_empty() {
    let tree = BkTree::new();
    assert!(tree.is_empty());
    assert_eq!(tree.len(), 0);
    assert!(!tree.contains("anything"));
    assert!(BkTree::default().is_empty());
}

#[test]
fn insert_reports_duplicates_and_tracks_len() {
    let mut tree = BkTree::new();
    assert_eq!(tree.insert("parse_expr"), Ok(true));
    assert_eq!(tree.insert("parse_stmt"), Ok(true));
    assert_eq!(tree.insert("parse_expr"), Ok(false));
    assert_eq!(tree.insert("parse_item"), Ok(true));
    assert_eq!(tree.insert("parse_stmt"), Ok(false));
    assert_eq!(tree.len(), 3);
    assert!(!tree.is_empty());
}

#[test]
fn contains_matches_inserted_set() {
    let words = corpus(17, 200);
    let tree = build(&words[..100]);
    for w in &words[..100] {
        assert!(tree.contains(w), "{w}");
    }
    for w in &words[100..] {
        assert!(!tree.contains(w), "{w}");
    }
    assert!(!tree.contains(""));
}

#[test]
fn empty_word_is_rejected() {
    let mut tree = BkTree::new();
    assert_eq!(tree.insert(""), Err(BkError::EmptyWord));
    assert!(tree.is_empty());
}

#[test]
fn too_long_word_is_rejected_at_char_limit() {
    let mut tree = BkTree::new();
    let at_limit = "a".repeat(MAX_WORD_CHARS);
    let over = "a".repeat(MAX_WORD_CHARS + 1);
    assert_eq!(tree.insert(&at_limit), Ok(true));
    assert_eq!(
        tree.insert(&over),
        Err(BkError::TooLong {
            max: MAX_WORD_CHARS
        })
    );
    // The limit counts chars, not bytes: 256 two-byte chars are accepted.
    assert_eq!(tree.insert(&"é".repeat(MAX_WORD_CHARS)), Ok(true));
    assert_eq!(tree.len(), 2);
}

#[test]
fn errors_display_meaningfully() {
    assert!(BkError::EmptyWord.to_string().contains("empty"));
    assert!(BkError::TooLong { max: 256 }.to_string().contains("256"));
}

// ---- search ----------------------------------------------------------------

#[test]
fn empty_tree_search_and_nearest_are_empty() {
    let tree = BkTree::new();
    assert!(tree.search("foo", 3).is_empty());
    assert!(tree.search("", usize::MAX).is_empty());
    assert!(tree.nearest("foo", 5).is_empty());
}

#[test]
fn exact_search_with_zero_tolerance() {
    let words = corpus(19, 300);
    let tree = build(&words);
    for w in words.iter().take(50) {
        assert_eq!(
            tree.search(w, 0),
            vec![Match {
                distance: 0,
                word: w.clone()
            }]
        );
    }
    assert!(tree.search("zzzzzz", 0).is_empty());
}

#[test]
fn search_t1_matches_brute_force_on_500_words() {
    let words = corpus(0x5eed, 500);
    let tree = build(&words);
    for q in queries(0xabc, 120) {
        assert_eq!(tree.search(&q, 1), brute_search(&words, &q, 1), "{q}");
    }
}

#[test]
fn search_t2_matches_brute_force_on_500_words() {
    let words = corpus(0x5eed, 500);
    let tree = build(&words);
    for q in queries(0xdef, 120) {
        assert_eq!(tree.search(&q, 2), brute_search(&words, &q, 2), "{q}");
    }
}

#[test]
fn search_large_tolerances_match_brute_force() {
    let words = corpus(23, 200);
    let tree = build(&words);
    for q in queries(29, 20) {
        for t in [3, 5, 9, usize::MAX] {
            assert_eq!(tree.search(&q, t), brute_search(&words, &q, t), "{q} t={t}");
        }
    }
    assert_eq!(tree.search("abc", usize::MAX).len(), words.len());
}

#[test]
fn empty_query_distance_is_word_length() {
    let mut tree = BkTree::new();
    for w in ["ab", "abc", "x", "café"] {
        tree.insert(w).expect("valid word");
    }
    let got = tree.search("", 3);
    let expected = vec![
        Match {
            distance: 1,
            word: "x".into(),
        },
        Match {
            distance: 2,
            word: "ab".into(),
        },
        Match {
            distance: 3,
            word: "abc".into(),
        },
    ];
    assert_eq!(got, expected);
}

#[test]
fn search_is_insertion_order_independent() {
    let words = corpus(31, 300);
    let forward = build(&words);
    let mut reversed_words = words.clone();
    reversed_words.reverse();
    let reversed = build(&reversed_words);
    // A deterministic shuffle via the LCG.
    let mut shuffled_words = words.clone();
    let mut rng = Lcg(37);
    for i in (1..shuffled_words.len()).rev() {
        let j = rng.below(i as u64 + 1);
        shuffled_words.swap(i, j);
    }
    let shuffled = build(&shuffled_words);
    for q in queries(41, 40) {
        for t in 0..=3 {
            let a = forward.search(&q, t);
            assert_eq!(a, reversed.search(&q, t), "{q} t={t}");
            assert_eq!(a, shuffled.search(&q, t), "{q} t={t}");
        }
        assert_eq!(forward.nearest(&q, 7), reversed.nearest(&q, 7), "{q}");
        assert_eq!(forward.nearest(&q, 7), shuffled.nearest(&q, 7), "{q}");
    }
}

#[test]
fn search_results_are_sorted_by_distance_then_word() {
    let words = corpus(43, 300);
    let tree = build(&words);
    for q in queries(47, 30) {
        let got = tree.search(&q, 3);
        assert!(
            got.windows(2)
                .all(|w| (w[0].distance, &w[0].word) < (w[1].distance, &w[1].word)),
            "{q}"
        );
    }
}

// ---- nearest ---------------------------------------------------------------

#[test]
fn nearest_zero_k_is_empty() {
    let tree = build(&corpus(53, 50));
    assert!(tree.nearest("abc", 0).is_empty());
}

#[test]
fn nearest_matches_brute_force() {
    let words = corpus(59, 500);
    let tree = build(&words);
    for q in queries(61, 60) {
        for k in [1, 2, 5, 17] {
            assert_eq!(
                tree.nearest(&q, k),
                brute_nearest(&words, &q, k),
                "{q} k={k}"
            );
        }
    }
}

#[test]
fn nearest_k_larger_than_tree_returns_all_sorted() {
    let words = corpus(67, 25);
    let tree = build(&words);
    let got = tree.nearest("abc", 1000);
    assert_eq!(got.len(), 25);
    assert_eq!(got, brute_nearest(&words, "abc", 1000));
}

#[test]
fn nearest_breaks_ties_by_word() {
    let mut tree = BkTree::new();
    // All four are one edit from "cat".
    for w in ["hat", "cut", "bat", "car"] {
        tree.insert(w).expect("valid word");
    }
    let got = tree.nearest("cat", 2);
    assert_eq!(words_of(&got), vec!["bat", "car"]);
    assert!(got.iter().all(|m| m.distance == 1));
    let all = tree.nearest("cat", 4);
    assert_eq!(words_of(&all), vec!["bat", "car", "cut", "hat"]);
}

// ---- identifier suggestions / determinism ----------------------------------

#[test]
fn suggests_snake_case_identifier_typos() {
    let mut tree = BkTree::new();
    for ident in [
        "parse_expr",
        "parse_stmt",
        "parse_item",
        "symbol_table",
        "resolve_path",
        "line_index",
        "token_kind",
        "safe_rename",
    ] {
        tree.insert(ident).expect("valid identifier");
    }
    // Transposition costs two edits.
    let got = tree.search("prase_expr", 2);
    assert_eq!(words_of(&got), vec!["parse_expr"]);
    assert_eq!(got[0].distance, 2);
    // A single dropped character.
    assert_eq!(
        words_of(&tree.search("symbl_table", 1)),
        vec!["symbol_table"]
    );
    // Ambiguous suffix typo: ranked strictly by distance.
    let got = tree.nearest("parse_itm", 3);
    let ranked: Vec<(&str, usize)> = got.iter().map(|m| (m.word.as_str(), m.distance)).collect();
    assert_eq!(
        ranked,
        vec![("parse_item", 1), ("parse_stmt", 2), ("parse_expr", 4)]
    );
    // Nothing close.
    assert!(tree.search("zzzzzzzz", 2).is_empty());
}

#[test]
fn repeated_runs_are_deterministic() {
    let words = corpus(71, 400);
    let first = build(&words);
    let second = build(&words);
    for q in queries(73, 30) {
        assert_eq!(first.search(&q, 2), second.search(&q, 2));
        assert_eq!(first.search(&q, 2), first.search(&q, 2));
        assert_eq!(first.nearest(&q, 9), second.nearest(&q, 9));
    }
}

#[test]
fn match_orders_by_distance_then_word() {
    let a = Match {
        distance: 1,
        word: "zeta".into(),
    };
    let b = Match {
        distance: 2,
        word: "alpha".into(),
    };
    let c = Match {
        distance: 2,
        word: "beta".into(),
    };
    let mut v = vec![c.clone(), b.clone(), a.clone()];
    v.sort();
    assert_eq!(v, vec![a, b, c]);
}
