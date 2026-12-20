//! Tests for `editor_shell::fuzzy`.

use editor_shell::fuzzy::{MAX_CANDIDATE_CHARS, MAX_QUERY_CHARS, Match, highlight, rank, score};

fn assert_match_invariants(query: &str, candidate: &str, m: &Match) {
    let q_chars: Vec<char> = query.chars().collect();
    let c_chars: Vec<char> = candidate.chars().collect();
    let case_sensitive = q_chars.iter().any(|c| c.is_uppercase());

    assert_eq!(
        m.positions.len(),
        q_chars.len(),
        "positions length must equal query char length for ({query:?}, {candidate:?})"
    );
    for w in m.positions.windows(2) {
        assert!(
            w[0] < w[1],
            "positions must be strictly increasing for ({query:?}, {candidate:?}): {:?}",
            m.positions
        );
    }
    for (&q, &pos) in q_chars.iter().zip(m.positions.iter()) {
        assert!(
            pos < c_chars.len(),
            "position {pos} out of bounds for {candidate:?}"
        );
        let c = c_chars[pos];
        let eq = if case_sensitive {
            q == c
        } else {
            q.to_lowercase().eq(c.to_lowercase())
        };
        assert!(
            eq,
            "char mismatch at pos {pos}: query char {q:?} vs candidate char {c:?} (case_sensitive={case_sensitive})"
        );
    }
}

#[test]
fn no_match_returns_none() {
    assert_eq!(score("xyz", "Open File"), None);
    assert_eq!(score("fo", "of"), None);
    assert_eq!(score("a", ""), None);
}

#[test]
fn empty_query_matches_with_zero() {
    let expected = Some(Match {
        score: 0,
        positions: Vec::new(),
    });
    assert_eq!(score("", "Open File"), expected);
    assert_eq!(score("", ""), expected);
    assert_eq!(score("", "Ünïcode"), expected);
}

#[test]
fn exact_match_beats_scattered() {
    let exact = score("file", "file").expect("exact match");
    let scattered = score("file", "f_i_l_e").expect("scattered match");
    assert_match_invariants("file", "file", &exact);
    assert_match_invariants("file", "f_i_l_e", &scattered);
    assert!(
        exact.score > scattered.score,
        "exact ({}) should beat scattered ({})",
        exact.score,
        scattered.score
    );
}

#[test]
fn prefix_beats_middle() {
    let prefix = score("save", "save_project").expect("prefix match");
    let middle = score("save", "autosave_project").expect("middle match");
    assert_match_invariants("save", "save_project", &prefix);
    assert_match_invariants("save", "autosave_project", &middle);
    assert!(
        prefix.score > middle.score,
        "prefix ({}) should beat middle ({})",
        prefix.score,
        middle.score
    );
}

#[test]
fn word_boundary_ranks_open_file_above_profile() {
    let candidates = ["profile", "Open File"];
    let ranked = rank("of", &candidates, 10);
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].0, 1, "Open File should rank first");
    assert_eq!(ranked[1].0, 0, "profile should rank second");
    assert_eq!(ranked[0].1.positions, vec![0, 5]);
    assert_eq!(ranked[1].1.positions, vec![2, 3]);
    assert!(ranked[0].1.score > ranked[1].1.score);
}

#[test]
fn word_boundary_all_separators() {
    let non_boundary = score("f", "xf").expect("non-boundary");
    for candidate in ["x_f", "x-f", "x f", "x/f", "x.f", "x:f"] {
        let m = score("f", candidate).expect("separator boundary match");
        assert_match_invariants("f", candidate, &m);
        assert_eq!(m.positions, vec![2]);
        assert_eq!(
            m.score,
            non_boundary.score + 10,
            "separator candidate {candidate:?} must get +10 word-boundary bonus"
        );
    }
}

#[test]
fn camel_case_boundary() {
    let m = score("sf", "saveFile").expect("camelCase match");
    assert_match_invariants("sf", "saveFile", &m);
    assert_eq!(m.positions, vec![0, 4]);
    // 16 + 12 (first) - 3 - 1 - 1 (gap "ave") + 16 + 10 (lower->Upper) = 49
    assert_eq!(m.score, 49);
}

#[test]
fn consecutive_bonus() {
    let consecutive = score("bc", "xbcx").expect("consecutive");
    let gapped = score("bc", "xbxc").expect("gapped");
    assert_eq!(consecutive.positions, vec![1, 2]);
    assert_eq!(gapped.positions, vec![1, 3]);
    // consecutive: 16 + (16 + 8) = 40; gapped: 16 - 3 + 16 = 29
    assert_eq!(consecutive.score, 40);
    assert_eq!(gapped.score, 29);
    assert!(consecutive.score > gapped.score);
}

#[test]
fn smart_case_lowercase_is_insensitive() {
    let m = score("openfile", "OpenFile").expect("case-insensitive match");
    assert_match_invariants("openfile", "OpenFile", &m);
    assert_eq!(m.positions, vec![0, 1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn smart_case_uppercase_is_sensitive() {
    assert_eq!(score("Open", "open file"), None);
    assert_eq!(score("oF", "openfile"), None);
    let m = score("oF", "openFile").expect("exact uppercase char must match");
    assert_match_invariants("oF", "openFile", &m);
    assert_eq!(m.positions, vec![0, 4]);
}

#[test]
fn positions_invariant_across_cases() {
    let pairs = [
        ("ed", "editor_shell"),
        ("pb", "path/to/bar.rs"),
        ("ab", "a_b_ab"),
        ("abc", "a1b2c3"),
        ("cmd", "command:run_cmd"),
        ("ss", "saveState"),
        ("nï", "Ünïcode"),
    ];
    for (q, c) in pairs {
        let m = score(q, c).expect("expected match");
        assert_match_invariants(q, c, &m);
    }
}

#[test]
fn unicode_candidate_char_indexing() {
    // 'Ü' (2 bytes), 'n' (1 byte), 'ï' (2 bytes), 'c','o','d','e' (1 byte each)
    let m = score("ünï", "Ünïcode").expect("unicode case-insensitive prefix");
    assert_match_invariants("ünï", "Ünïcode", &m);
    assert_eq!(m.positions, vec![0, 1, 2]);

    let tail = score("code", "Ünïcode").expect("unicode tail");
    assert_match_invariants("code", "Ünïcode", &tail);
    assert_eq!(tail.positions, vec![3, 4, 5, 6]);
    assert_eq!(highlight("Ünïcode", &tail.positions, "[", "]"), "Ünï[code]");
}

#[test]
fn over_length_candidate_skipped() {
    let exact_limit = "a".repeat(MAX_CANDIDATE_CHARS);
    assert!(score("a", &exact_limit).is_some());

    let over_limit = "a".repeat(MAX_CANDIDATE_CHARS + 1);
    assert_eq!(score("a", &over_limit), None);
}

#[test]
fn over_length_query_returns_none() {
    let exact_query = "a".repeat(MAX_QUERY_CHARS);
    let cand = "a".repeat(MAX_QUERY_CHARS);
    let m = score(&exact_query, &cand).expect("max length query should match");
    assert_eq!(m.positions.len(), MAX_QUERY_CHARS);

    let over_query = "a".repeat(MAX_QUERY_CHARS + 1);
    let longer_cand = "a".repeat(MAX_QUERY_CHARS + 1);
    assert_eq!(score(&over_query, &longer_cand), None);
}

#[test]
fn rank_tie_break_by_length_then_index() {
    // All four contain "ab" strictly in the middle with no boundaries, so all score 40.
    let candidates = ["xxxabxxx", "xabx", "yaby", "xabxx"];
    let ranked = rank("ab", &candidates, 10);
    let indices: Vec<usize> = ranked.iter().map(|(i, _)| *i).collect();
    // "xabx" (len 4, idx 1), "yaby" (len 4, idx 2), "xabxx" (len 5, idx 3), "xxxabxxx" (len 8, idx 0)
    assert_eq!(indices, vec![1, 2, 3, 0]);
    assert!(ranked.iter().all(|(_, m)| m.score == 40));
}

#[test]
fn rank_limit_truncation() {
    let candidates = ["a_b_c", "abc", "ab", "abx", "xxabxx"];
    let full = rank("ab", &candidates, 10);
    assert_eq!(full.len(), 5);
    let top2 = rank("ab", &candidates, 2);
    assert_eq!(top2.len(), 2);
    assert_eq!(top2, full[..2].to_vec());
}

#[test]
fn rank_limit_zero() {
    let candidates = ["alpha", "beta", "gamma"];
    assert!(rank("a", &candidates, 0).is_empty());
    assert!(rank("", &candidates, 0).is_empty());
}

#[test]
fn highlight_merges_adjacent_runs() {
    assert_eq!(
        highlight("Open File", &[0, 1, 5, 6], "[", "]"),
        "[Op]en [Fi]le"
    );
    assert_eq!(highlight("abc", &[0, 1, 2], "<b>", "</b>"), "<b>abc</b>");
    assert_eq!(highlight("abc", &[0, 2], "[", "]"), "[a]b[c]");
    assert_eq!(highlight("abc", &[2], "[", "]"), "ab[c]");
}

#[test]
fn highlight_no_positions() {
    assert_eq!(highlight("Open File", &[], "[", "]"), "Open File");
    assert_eq!(highlight("", &[], "[", "]"), "");
}

#[test]
fn highlight_handles_unsorted_duplicates_and_out_of_bounds() {
    assert_eq!(highlight("", &[0, 1], "[", "]"), "");
    assert_eq!(highlight("abc", &[99, 100], "[", "]"), "abc");
    assert_eq!(highlight("abcd", &[2, 1, 1, 9, 0], "[", "]"), "[abc]d");
}

#[test]
fn golden_scores_five_fixed_pairs() {
    let cases = [
        ("foo", "foo", 96, vec![0, 1, 2]),
        ("of", "Open File", 48, vec![0, 5]),
        ("of", "profile", 40, vec![2, 3]),
        ("sf", "saveFile", 49, vec![0, 4]),
        ("f", "a/f", 26, vec![2]),
    ];
    for (q, c, expected_score, expected_positions) in cases {
        let m = score(q, c).expect("golden pair must match");
        assert_match_invariants(q, c, &m);
        assert_eq!(
            m.score, expected_score,
            "golden score mismatch for ({q:?}, {c:?})"
        );
        assert_eq!(
            m.positions, expected_positions,
            "golden positions mismatch for ({q:?}, {c:?})"
        );
    }
}

#[test]
fn query_longer_than_candidate_returns_none() {
    assert_eq!(score("abcdef", "abc"), None);
    assert_eq!(score("aa", "a"), None);
    assert_eq!(score("ab", ""), None);
}

#[test]
fn exact_prefix_bonus_beats_later_camel_boundary() {
    // Prefix [0, 1]: (16+12) + (16+8) + 20 = 72
    // Later [4, 5]:  (16+10) + (16+8+10)   = 60
    let m = score("ab", "abx_aB").expect("prefix match");
    assert_match_invariants("ab", "abx_aB", &m);
    assert_eq!(m.positions, vec![0, 1]);
    assert_eq!(m.score, 72);
}

#[test]
fn rank_skips_over_length_and_non_matching() {
    let over = "z".repeat(MAX_CANDIDATE_CHARS + 5);
    let candidates = [over.as_str(), "nope", "zebra", "az"];
    let ranked = rank("z", &candidates, 10);
    let indices: Vec<usize> = ranked.iter().map(|(i, _)| *i).collect();
    assert_eq!(indices, vec![2, 3]);
}
