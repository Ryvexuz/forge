use code_editor::fuzzy::{
    BONUS_BOUNDARY, BONUS_CAMEL_CASE, BONUS_CONSECUTIVE, BONUS_PATH_SEPARATOR, BONUS_START,
    CaseMode, FuzzyMatch, FuzzyOptions, MAX_DP_CANDIDATE_CHARS, PENALTY_GAP_EXTENSION,
    PENALTY_GAP_START, rank, score,
};

fn default_opts() -> FuzzyOptions {
    FuzzyOptions::default()
}

fn ranked_strings<'a>(query: &str, candidates: &[&'a str], opts: FuzzyOptions) -> Vec<&'a str> {
    rank(query, candidates, opts)
        .into_iter()
        .map(|m| candidates[m.index])
        .collect()
}

fn assert_match_invariants(query: &str, candidate: &str, m: &FuzzyMatch, case_sensitive: bool) {
    let q_chars: Vec<char> = query.chars().collect();
    let c_chars: Vec<char> = candidate.chars().collect();

    assert_eq!(
        m.positions.len(),
        q_chars.len(),
        "positions len must equal query char len for query={query:?} candidate={candidate:?}"
    );

    for pair in m.positions.windows(2) {
        assert!(
            pair[0] < pair[1],
            "positions must be strictly increasing: {:?} for query={query:?} candidate={candidate:?}",
            m.positions
        );
    }

    for (&pos, &qc) in m.positions.iter().zip(q_chars.iter()) {
        assert!(
            pos < c_chars.len(),
            "position {pos} out of bounds for len {}",
            c_chars.len()
        );
        let cc = c_chars[pos];
        if case_sensitive {
            assert_eq!(
                qc, cc,
                "exact char mismatch at pos={pos} query={query:?} candidate={candidate:?}"
            );
        } else {
            assert!(
                qc.to_lowercase().eq(cc.to_lowercase()),
                "case-insensitive char mismatch at pos={pos} query={query:?} candidate={candidate:?}"
            );
        }
    }
}

#[test]
fn empty_candidate_never_matches() {
    let opts = default_opts();
    assert_eq!(score("a", "", opts), None);
    assert_eq!(score("", "", opts), None);
    assert_eq!(score("abc", "", opts), None);

    let ranked = rank("a", &["", ""], opts);
    assert!(ranked.is_empty());

    let ranked_empty_q = rank("", &["", "alpha", "", "beta"], opts);
    let indices: Vec<usize> = ranked_empty_q.iter().map(|m| m.index).collect();
    assert_eq!(indices, vec![1, 3]);
}

#[test]
fn empty_query_matches_all_with_score_zero_preserving_order() {
    let opts = default_opts();
    let candidates = ["long_candidate_name", "a", "mid", "bb"];
    let results = rank("", &candidates, opts);

    assert_eq!(results.len(), candidates.len());
    for (expected_idx, m) in results.iter().enumerate() {
        assert_eq!(m.index, expected_idx);
        assert_eq!(m.score, 0);
        assert!(m.positions.is_empty());
    }

    let single = score("", "anything", opts).expect("empty query matches non-empty candidate");
    assert_eq!(single.index, 0);
    assert_eq!(single.score, 0);
    assert!(single.positions.is_empty());
}

#[test]
fn subsequence_filtering_rejects_non_matches() {
    let opts = default_opts();
    assert_eq!(score("abc", "ab", opts), None);
    assert_eq!(score("abc", "cba", opts), None);
    assert_eq!(score("abc", "a_b_d", opts), None);
    assert_eq!(score("xyz", "abcdef", opts), None);

    let candidates = ["cba", "foo", "a_b_c", "bar", "axbxc"];
    assert_eq!(
        ranked_strings("abc", &candidates, opts),
        vec!["a_b_c", "axbxc"]
    );
}

#[test]
fn word_boundary_bonus_ranks_foo_bar_above_fxxbxx() {
    let opts = default_opts();
    let candidates = ["fxxbxx", "foo_bar"];
    assert_eq!(
        ranked_strings("fb", &candidates, opts),
        vec!["foo_bar", "fxxbxx"]
    );

    let m_bound = score("fb", "foo_bar", opts).unwrap();
    let m_flat = score("fb", "fxxbxx", opts).unwrap();
    assert!(m_bound.score > m_flat.score);
    assert_eq!(m_bound.positions, vec![0, 4]);

    for delimited in ["foo-bar", "foo.bar", "foo bar", "foo:bar"] {
        let m = score("fb", delimited, opts).unwrap();
        assert!(
            m.score > m_flat.score,
            "expected {delimited:?} ({}) > fxxbxx ({})",
            m.score,
            m_flat.score
        );
        assert_eq!(m.positions, vec![0, 4]);
    }
}

#[test]
fn camelcase_bonus_ranks_camel_above_flat() {
    let opts = default_opts();
    let s_camel = score("fb", "fooBar", opts).unwrap();
    let s_flat = score("fb", "foobar", opts).unwrap();
    let s_noise = score("fb", "fxxbxx", opts).unwrap();
    assert!(s_camel.score > s_flat.score);
    assert!(s_camel.score > s_noise.score);
    assert_eq!(s_camel.positions, vec![0, 3]);

    let candidates = ["getusername", "getUserName", "gxxxuxxxn"];
    assert_eq!(
        ranked_strings("gun", &candidates, opts),
        vec!["getUserName", "getusername", "gxxxuxxxn"]
    );
}

#[test]
fn digit_transition_bonus() {
    let opts = default_opts();
    let s_digit = score("h2p", "http2Proxy", opts).unwrap();
    let s_flat = score("h2p", "htxx2xpxxx", opts).unwrap();
    assert!(s_digit.score > s_flat.score);
    assert_match_invariants("h2p", "http2Proxy", &s_digit, false);

    let s_v2 = score("v2", "apiVersion2", opts).unwrap();
    let s_v2_mid = score("v2", "av2x", opts).unwrap();
    assert_match_invariants("v2", "apiVersion2", &s_v2, false);
    assert_match_invariants("v2", "av2x", &s_v2_mid, false);
    assert!(s_v2.score > s_v2_mid.score);
}

#[test]
fn path_separator_bonus_unix_and_windows() {
    let opts = default_opts();
    let s_unix = score("main", "src/main.rs", opts).unwrap();
    let s_win = score("main", r"src\main.rs", opts).unwrap();
    let s_under = score("main", "src_main.rs", opts).unwrap();
    let s_mid = score("main", "domain.rs", opts).unwrap();

    assert_eq!(s_unix.score, s_win.score);
    assert_eq!(s_unix.positions, s_win.positions);
    assert!(s_unix.score > s_under.score);
    assert!(s_under.score > s_mid.score);

    let candidates = ["domain.rs", "src_main.rs", "src/main.rs"];
    assert_eq!(
        ranked_strings("main", &candidates, opts),
        vec!["src/main.rs", "src_main.rs", "domain.rs"]
    );
}

#[test]
fn consecutive_bonus_beats_scattered_boundaries() {
    let opts = default_opts();
    let s_consec = score("abc", "abc", opts).unwrap();
    let s_path = score("abc", "a/b/c", opts).unwrap();
    let s_under = score("abc", "a_b_c", opts).unwrap();
    let s_flat = score("abc", "a_x_b_x_c", opts).unwrap();

    assert!(s_consec.score > s_path.score);
    assert!(s_path.score > s_under.score);
    assert!(s_under.score > s_flat.score);

    let s_mid_consec = score("main", "xmainx", opts).unwrap();
    let s_mid_scat = score("main", "xm_a_i_nx", opts).unwrap();
    assert!(s_mid_consec.score > s_mid_scat.score);
}

#[test]
fn exact_prefix_strictly_beats_scattered_and_non_prefix() {
    let opts = default_opts();
    let cases = [
        (
            "foo",
            "foobar",
            vec![
                "f_o_o_bar",
                "f/o/o/bar",
                "x/foo",
                "x_foo",
                "xfoo",
                "f o o bar",
            ],
        ),
        (
            "edit",
            "editor.rs",
            vec!["e/d/i/t.rs", "e_d_i_t.rs", "code/edit", "my_edit", "xedit"],
        ),
        (
            "ab",
            "abacus",
            vec!["a/b", "a_b", "a b", "axb", "x/ab", "x_ab", "xab"],
        ),
    ];

    for (query, prefix_cand, others) in cases {
        let p = score(query, prefix_cand, opts).unwrap();
        assert_eq!(p.positions, (0..query.chars().count()).collect::<Vec<_>>());
        for other in others {
            let o = score(query, other, opts).unwrap();
            assert!(
                p.score > o.score,
                "expected prefix {prefix_cand:?} ({}) > {other:?} ({}) for query {query:?}",
                p.score,
                o.score
            );
        }
    }
}

#[test]
fn smart_case_insensitive_when_query_lowercase() {
    let opts = FuzzyOptions {
        case_sensitive: CaseMode::Smart,
        ..default_opts()
    };
    let m = score("foobar", "FooBar", opts).expect("lowercase smart query should match mixed case");
    assert_eq!(m.positions, vec![0, 1, 2, 3, 4, 5]);
    assert!(score("abc", "ABC", opts).is_some());
}

#[test]
fn smart_case_sensitive_when_query_has_uppercase() {
    let opts = FuzzyOptions {
        case_sensitive: CaseMode::Smart,
        ..default_opts()
    };
    assert!(score("Foo", "foobar", opts).is_none());
    assert!(score("Foo", "FooBar", opts).is_some());
    assert!(score("fB", "foobar", opts).is_none());
    assert!(score("fB", "fooBar", opts).is_some());

    // Unicode uppercase triggers smart sensitivity.
    assert!(score("É", "café", opts).is_none());
    assert!(score("É", "cafÉ", opts).is_some());
}

#[test]
fn case_sensitive_mode_enforces_exact_case() {
    let opts = FuzzyOptions {
        case_sensitive: CaseMode::Sensitive,
        ..default_opts()
    };
    assert!(score("foo", "Foo", opts).is_none());
    assert!(score("foo", "FOO", opts).is_none());
    assert!(score("foo", "foo", opts).is_some());
    assert!(score("Foo", "foo", opts).is_none());
}

#[test]
fn case_insensitive_mode_ignores_case() {
    let opts = FuzzyOptions {
        case_sensitive: CaseMode::Insensitive,
        ..default_opts()
    };
    assert!(score("FOO", "foobar", opts).is_some());
    assert!(score("fOo", "FoO", opts).is_some());
    assert!(score("É", "café", opts).is_some());
    assert!(score("Ω", "αβω", opts).is_some());
}

#[test]
fn unicode_matching_and_char_indices() {
    let opts = default_opts();

    // Multi-byte emoji + ASCII: char indices must NOT be byte offsets.
    let cand = "🚀_foo_bar";
    let m = score("fb", cand, opts).unwrap();
    assert_eq!(m.positions, vec![2, 6]);
    assert_match_invariants("fb", cand, &m, false);

    // Accented Latin.
    let m_lat = score("cafe", "café", opts);
    assert!(
        m_lat.is_none(),
        "distinct base letters should not fold diacritics"
    );
    let m_acc = score("é", "🚀café", opts).unwrap();
    assert_eq!(m_acc.positions, vec![4]);
    assert_match_invariants("é", "🚀café", &m_acc, false);

    // Cyrillic case-insensitive.
    let m_cyr = score("привет", "Мир_Привет", opts).unwrap();
    assert_eq!(m_cyr.positions, vec![4, 5, 6, 7, 8, 9]);
    assert_match_invariants("привет", "Мир_Привет", &m_cyr, false);

    // Greek case-insensitive.
    let m_gr = score("ω", "α/Ω/β", opts).unwrap();
    assert_eq!(m_gr.positions, vec![2]);
    assert_match_invariants("ω", "α/Ω/β", &m_gr, false);

    // CJK.
    let m_cjk = score("編集", "コード_編集_ツール", opts).unwrap();
    assert_eq!(m_cjk.positions, vec![4, 5]);
    assert_match_invariants("編集", "コード_編集_ツール", &m_cjk, false);
}

#[test]
fn unicode_kelvin_sign_case_folding() {
    let opts = FuzzyOptions {
        case_sensitive: CaseMode::Insensitive,
        ..default_opts()
    };
    // U+212A (3 UTF-8 bytes) lowercases to 'k' (1 UTF-8 byte).
    let m = score("\u{212A}", "k", opts).expect("kelvin sign should match lowercase 'k'");
    assert_eq!(m.positions, vec![0]);
    assert_match_invariants("\u{212A}", "k", &m, false);
}

#[test]
fn positions_invariant_strictly_increasing_and_matching() {
    let opts = default_opts();
    let queries = ["a", "fb", "main", "sr", "ed", "Foo", "αβ", "🚀b"];
    let candidates = [
        "src/main.rs",
        "foo_bar",
        "fooBarBaz",
        "fxxx_foo_bar",
        "code_editor/src/fuzzy.rs",
        r"domains\dev\code-editor\src\fuzzy.rs",
        "α_β_γ",
        "🚀_a_b_c",
        "xFooBar",
    ];

    for q in queries {
        let sensitive = q.chars().any(char::is_uppercase);
        for c in candidates {
            if let Some(m) = score(q, c, opts) {
                assert_match_invariants(q, c, &m, sensitive);
            }
        }
    }
}

#[test]
fn dp_chooses_optimal_alignment_over_greedy() {
    let opts = default_opts();

    let m1 = score("fb", "fxxx_foo_bar", opts).unwrap();
    assert_eq!(m1.positions, vec![5, 9]);
    assert_match_invariants("fb", "fxxx_foo_bar", &m1, false);

    let m2 = score("abc", "axbxc_abc", opts).unwrap();
    assert_eq!(m2.positions, vec![6, 7, 8]);
    assert_match_invariants("abc", "axbxc_abc", &m2, false);
}

#[test]
fn ranking_tie_breaks_by_shorter_length_then_original_index() {
    let opts = default_opts();

    // Exact prefix matches tie on score; shorter length wins, then original index.
    let candidates = ["foo_long_suffix", "foo_1", "foo_2", "foo"];
    let results = rank("foo", &candidates, opts);
    let ordered: Vec<(usize, &str)> = results
        .iter()
        .map(|m| (m.index, candidates[m.index]))
        .collect();
    assert_eq!(
        ordered,
        vec![
            (3, "foo"),
            (1, "foo_1"),
            (2, "foo_2"),
            (0, "foo_long_suffix"),
        ]
    );
    assert_eq!(results[1].score, results[2].score);
    assert!(results[1].index < results[2].index);
}

#[test]
fn max_candidates_zero_returns_empty() {
    let opts = FuzzyOptions {
        case_sensitive: CaseMode::Smart,
        max_candidates: 0,
    };
    assert!(rank("a", &["alpha", "beta"], opts).is_empty());
    assert!(rank("", &["alpha", "beta"], opts).is_empty());
}

#[test]
fn max_candidates_truncates_after_sorting() {
    let opts = FuzzyOptions {
        case_sensitive: CaseMode::Smart,
        max_candidates: 1,
    };
    let candidates = ["fxxbxx", "foobar", "foo_bar"];
    let results = rank("fb", &candidates, opts);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].index, 2);
    assert_eq!(candidates[results[0].index], "foo_bar");

    let empty_q = rank("", &candidates, opts);
    assert_eq!(empty_q.len(), 1);
    assert_eq!(empty_q[0].index, 0);
}

#[test]
fn long_candidate_fallback_at_and_above_cap() {
    let opts = default_opts();

    // Exactly at DP cap.
    let at_cap = format!("{}_foo_bar", "x".repeat(MAX_DP_CANDIDATE_CHARS - 8));
    assert_eq!(at_cap.chars().count(), MAX_DP_CANDIDATE_CHARS);
    let m_at = score("fb", &at_cap, opts).unwrap();
    assert_match_invariants("fb", &at_cap, &m_at, false);

    // One char above cap triggers greedy fallback.
    let over_cap = format!("{}_foo_bar", "x".repeat(MAX_DP_CANDIDATE_CHARS - 7));
    assert_eq!(over_cap.chars().count(), MAX_DP_CANDIDATE_CHARS + 1);
    let m_over = score("fb", &over_cap, opts).unwrap();
    assert_match_invariants("fb", &over_cap, &m_over, false);

    // Very long candidate with trailing exact match tightens properly.
    let trailing = format!("a{}abc", "x".repeat(4996));
    assert_eq!(trailing.chars().count(), 5000);
    let m_trail = score("abc", &trailing, opts).unwrap();
    assert_eq!(m_trail.positions, vec![4997, 4998, 4999]);
    assert_match_invariants("abc", &trailing, &m_trail, false);

    // Very long candidate with exact prefix keeps the prefix match.
    let prefix = format!("abc{}abc", "x".repeat(4994));
    let m_pref = score("abc", &prefix, opts).unwrap();
    assert_eq!(m_pref.positions, vec![0, 1, 2]);
    assert_match_invariants("abc", &prefix, &m_pref, false);

    // Non-matching long candidate returns None quickly.
    let miss = "x".repeat(5000);
    assert_eq!(score("abc", &miss, opts), None);
}

#[test]
fn determinism_across_repeated_runs() {
    let opts = default_opts();
    let candidates = [
        "domains/dev/code-editor/src/buffer.rs",
        r"domains\dev\code-editor\src\fuzzy.rs",
        "domains/dev/code-editor/src/fuzzy.rs",
        "foo_bar_baz",
        "fooBarBaz",
        "🚀_fuzzy_match",
        "fuzzy",
        "f_u_z_z_y",
        "not_a_match",
    ];

    let baseline = rank("fz", &candidates, opts);
    assert!(!baseline.is_empty());
    for _ in 0..10 {
        assert_eq!(rank("fz", &candidates, opts), baseline);
    }

    let baseline_score = score("fuzzy", "domains/dev/code-editor/src/fuzzy.rs", opts);
    for _ in 0..10 {
        assert_eq!(
            score("fuzzy", "domains/dev/code-editor/src/fuzzy.rs", opts),
            baseline_score
        );
    }
}

#[test]
fn score_constants_satisfy_ordering_invariant() {
    const {
        assert!(BONUS_START > BONUS_PATH_SEPARATOR);
        assert!(BONUS_PATH_SEPARATOR > BONUS_BOUNDARY);
        assert!(BONUS_BOUNDARY > BONUS_CAMEL_CASE);
        assert!(BONUS_CAMEL_CASE > 0);
        assert!(PENALTY_GAP_START < PENALTY_GAP_EXTENSION);
        assert!(PENALTY_GAP_EXTENSION < 0);
        assert!(
            BONUS_CONSECUTIVE > BONUS_PATH_SEPARATOR + PENALTY_GAP_START,
            "consecutive bonus must dominate any single jump to a boundary"
        );
    }
}

#[test]
fn query_longer_than_candidate_returns_none() {
    let opts = default_opts();
    assert_eq!(score("abcdef", "abc", opts), None);
    assert_eq!(score("αβγδ", "αβ", opts), None);
    assert_eq!(score("ab", "a", opts), None);
}

#[test]
fn match_index_is_zero_in_score_and_original_in_rank() {
    let opts = default_opts();
    let s = score("b", "bar", opts).unwrap();
    assert_eq!(s.index, 0);

    let candidates = ["zzz", "xxx", "bar", "yyy"];
    let r = rank("b", &candidates, opts);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].index, 2);
}

#[test]
fn non_ascii_word_boundary_and_whitespace() {
    let opts = default_opts();
    let s_tab = score("fb", "foo\tbar", opts).unwrap();
    let s_nl = score("fb", "foo\nbar", opts).unwrap();
    let s_nbsp = score("fb", "foo\u{00A0}bar", opts).unwrap();
    let s_flat = score("fb", "fxxbxx", opts).unwrap();

    for m in [&s_tab, &s_nl, &s_nbsp] {
        assert!(m.score > s_flat.score);
        assert_eq!(m.positions, vec![0, 4]);
    }
}
