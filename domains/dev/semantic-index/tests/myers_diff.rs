//! Tests for `semantic_index::myers_diff`.

use std::time::Instant;

use semantic_index::myers_diff::{
    DiffError, Edit, Hunk, MAX_CONTEXT, MAX_INPUT_LEN, diff, diff_lines, edit_distance,
    render_unified, split_lines, try_diff, unified,
};

/// Applies `edits` to `a`, taking inserted elements from `b`. Returns `None`
/// if the script is malformed (out-of-order or skipped indices, or an
/// `Equal` pairing unequal elements).
fn apply<T: Eq + Clone>(a: &[T], b: &[T], edits: &[Edit]) -> Option<Vec<T>> {
    let (mut ai, mut bi) = (0usize, 0usize);
    let mut out = Vec::new();
    for e in edits {
        match *e {
            Edit::Equal { a: x, b: y } => {
                if x != ai || y != bi || a.get(x)? != b.get(y)? {
                    return None;
                }
                out.push(a[x].clone());
                ai += 1;
                bi += 1;
            }
            Edit::Delete { a: x } => {
                if x != ai || x >= a.len() {
                    return None;
                }
                ai += 1;
            }
            Edit::Insert { b: y } => {
                if y != bi || y >= b.len() {
                    return None;
                }
                out.push(b[y].clone());
                bi += 1;
            }
        }
    }
    (ai == a.len() && bi == b.len()).then_some(out)
}

/// Reference O(NM) insert/delete distance via LCS dynamic programming.
fn dp_distance<T: Eq>(a: &[T], b: &[T]) -> usize {
    let mut prev = vec![0usize; b.len() + 1];
    for x in a {
        let mut cur = vec![0usize; b.len() + 1];
        for (j, y) in b.iter().enumerate() {
            cur[j + 1] = if x == y {
                prev[j] + 1
            } else {
                prev[j + 1].max(cur[j])
            };
        }
        prev = cur;
    }
    a.len() + b.len() - 2 * prev[b.len()]
}

fn changes(edits: &[Edit]) -> usize {
    edits
        .iter()
        .filter(|e| !matches!(e, Edit::Equal { .. }))
        .count()
}

/// Checks validity, roundtrip and minimality of `diff(a, b)`.
fn check<T: Eq + Clone + std::fmt::Debug>(a: &[T], b: &[T]) -> Vec<Edit> {
    let edits = diff(a, b);
    assert_eq!(
        apply(a, b, &edits).as_deref(),
        Some(b),
        "roundtrip {a:?} -> {b:?}"
    );
    assert_eq!(
        changes(&edits),
        dp_distance(a, b),
        "minimality {a:?} -> {b:?}"
    );
    edits
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn numbered(n: usize) -> String {
    (1..=n).map(|i| format!("l{i}\n")).collect()
}

#[test]
fn empty_vs_empty_is_empty_script() {
    let e: [u8; 0] = [];
    assert!(diff(&e, &e).is_empty());
    assert!(diff_lines("", "").is_empty());
    assert_eq!(unified("", "", 3), Ok(vec![]));
    assert_eq!(edit_distance(&e, &e), 0);
}

#[test]
fn empty_a_gives_all_inserts() {
    let b = [1, 2, 3];
    let edits = check(&[], &b);
    assert_eq!(
        edits,
        vec![
            Edit::Insert { b: 0 },
            Edit::Insert { b: 1 },
            Edit::Insert { b: 2 }
        ]
    );
}

#[test]
fn empty_b_gives_all_deletes() {
    let a = ['x', 'y'];
    let edits = check(&a, &[]);
    assert_eq!(edits, vec![Edit::Delete { a: 0 }, Edit::Delete { a: 1 }]);
}

#[test]
fn identical_gives_all_equal_and_no_hunks() {
    let a = [5, 6, 7, 8];
    let edits = check(&a, &a);
    assert_eq!(
        edits,
        (0..4)
            .map(|i| Edit::Equal { a: i, b: i })
            .collect::<Vec<_>>()
    );
    let text = numbered(20);
    assert_eq!(unified(&text, &text, 3), Ok(vec![]));
    assert_eq!(render_unified(&[]), "");
}

#[test]
fn single_substitution_is_delete_then_insert() {
    let edits = check(&[1, 2, 3], &[1, 9, 3]);
    assert_eq!(
        edits,
        vec![
            Edit::Equal { a: 0, b: 0 },
            Edit::Delete { a: 1 },
            Edit::Insert { b: 1 },
            Edit::Equal { a: 2, b: 2 },
        ]
    );
}

#[test]
fn classic_myers_example_has_distance_five() {
    let a: Vec<char> = "ABCABBA".chars().collect();
    let b: Vec<char> = "CBABAC".chars().collect();
    let edits = check(&a, &b);
    assert_eq!(changes(&edits), 5);
    assert_eq!(edit_distance(&a, &b), 5);
}

#[test]
fn prefix_only_change() {
    let edits = check(&[0, 0, 1, 2, 3], &[9, 1, 2, 3]);
    assert_eq!(changes(&edits), 3);
    assert_eq!(
        edits[..3],
        [
            Edit::Delete { a: 0 },
            Edit::Delete { a: 1 },
            Edit::Insert { b: 0 }
        ]
    );
}

#[test]
fn suffix_only_change() {
    let edits = check(&[1, 2, 3, 4], &[1, 2, 3, 7, 8]);
    assert_eq!(
        edits[3..],
        [
            Edit::Delete { a: 3 },
            Edit::Insert { b: 3 },
            Edit::Insert { b: 4 }
        ]
    );
}

#[test]
fn reversed_sequence_keeps_one_element() {
    let a: Vec<u32> = (0..10).collect();
    let b: Vec<u32> = (0..10).rev().collect();
    let edits = check(&a, &b);
    // LCS of a sequence and its reverse (distinct elements) is 1.
    assert_eq!(changes(&edits), 18);
}

#[test]
fn minimal_against_dp_on_seeded_random_cases() {
    let mut rng = Lcg(0x5eed_2902);
    for case in 0..200 {
        let alphabet = 1 + rng.below(6);
        let na = rng.below(40) as usize;
        let nb = rng.below(40) as usize;
        let a: Vec<u64> = (0..na).map(|_| rng.below(alphabet)).collect();
        let mut b: Vec<u64> = (0..nb).map(|_| rng.below(alphabet)).collect();
        if case % 3 == 0 {
            // Near-duplicates exercise long snakes.
            b = a.clone();
            for _ in 0..rng.below(5) {
                if !b.is_empty() {
                    let i = rng.below(b.len() as u64) as usize;
                    b[i] = rng.below(alphabet + 2);
                }
            }
        }
        check(&a, &b);
        check(&b, &a);
    }
}

#[test]
fn apply_script_roundtrip_on_lines() {
    let a = "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n";
    let b = "fn main() {\n    let x = 2;\n    let y = x;\n    println!(\"{y}\");\n}\n";
    let (al, bl) = (split_lines(a), split_lines(b));
    let edits = diff_lines(a, b);
    let rebuilt = apply(&al, &bl, &edits).expect("valid script");
    assert_eq!(rebuilt.concat(), b);
    assert_eq!(changes(&edits), dp_distance(&al, &bl));
}

#[test]
fn split_lines_trailing_newline_semantics() {
    assert!(split_lines("").is_empty());
    assert_eq!(split_lines("\n"), vec!["\n"]);
    assert_eq!(split_lines("a"), vec!["a"]);
    assert_eq!(split_lines("a\n"), vec!["a\n"]);
    assert_eq!(split_lines("a\n\nb"), vec!["a\n", "\n", "b"]);
    // A missing final newline is a real change.
    assert_eq!(
        diff_lines("a\n", "a"),
        vec![Edit::Delete { a: 0 }, Edit::Insert { b: 0 }]
    );
}

#[test]
fn hunk_header_numbering_with_zero_length_sides() {
    // Whole file added: old side is empty and numbered 0.
    let h = unified("", "x\ny\n", 3).unwrap();
    assert_eq!(
        (h[0].a_start, h[0].a_len, h[0].b_start, h[0].b_len),
        (0, 0, 1, 2)
    );
    // Whole file removed.
    let h = unified("x\ny\n", "", 3).unwrap();
    assert_eq!(
        (h[0].a_start, h[0].a_len, h[0].b_start, h[0].b_len),
        (1, 2, 0, 0)
    );
    // Pure insertion after line 2 with no context: old side "-2,0".
    let h = unified("a\nb\nc\n", "a\nb\nX\nc\n", 0).unwrap();
    assert_eq!(render_unified(&h), "@@ -2,0 +3,1 @@\n+X\n");
    // Pure deletion of line 1 with no context: new side "+0,0".
    let h = unified("a\nb\n", "b\n", 0).unwrap();
    assert_eq!(render_unified(&h), "@@ -1,1 +0,0 @@\n-a\n");
}

#[test]
fn overlapping_context_windows_merge() {
    let a = numbered(12);
    // Change lines 3 and 7: 3 equal lines between them.
    let b = a.replace("l3\n", "L3\n").replace("l7\n", "L7\n");
    let merged = unified(&a, &b, 2).unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!((merged[0].a_start, merged[0].a_len), (1, 9));
    assert_eq!((merged[0].b_start, merged[0].b_len), (1, 9));
    let split = unified(&a, &b, 1).unwrap();
    assert_eq!(split.len(), 2);
    assert_eq!((split[0].a_start, split[0].a_len), (2, 3));
    assert_eq!((split[1].a_start, split[1].a_len), (6, 3));
}

#[test]
fn context_zero_emits_only_changes() {
    let a = numbered(6);
    let b = a.replace("l2\n", "X\n").replace("l5\n", "Y\n");
    let h = unified(&a, &b, 0).unwrap();
    assert_eq!(
        render_unified(&h),
        "@@ -2,1 +2,1 @@\n-l2\n+X\n@@ -5,1 +5,1 @@\n-l5\n+Y\n"
    );
    assert!(h.iter().all(|h| h.lines.iter().all(|(t, _)| *t != ' ')));
}

#[test]
fn render_unified_golden() {
    let a = "a\nb\nc\nd\ne\nf\ng\nh\n";
    let b = "a\nb\nc\nD\ne\nf\ng\nh\ni\n";
    let hunks = unified(a, b, 1).unwrap();
    assert_eq!(
        hunks[0],
        Hunk {
            a_start: 3,
            a_len: 3,
            b_start: 3,
            b_len: 3,
            lines: vec![
                (' ', "c\n".into()),
                ('-', "d\n".into()),
                ('+', "D\n".into()),
                (' ', "e\n".into()),
            ],
        }
    );
    assert_eq!(
        render_unified(&hunks),
        "@@ -3,3 +3,3 @@\n c\n-d\n+D\n e\n@@ -8,1 +8,2 @@\n h\n+i\n"
    );
}

#[test]
fn render_marks_missing_final_newline() {
    let hunks = unified("a\nb", "a\nc", 1).unwrap();
    assert_eq!(
        render_unified(&hunks),
        "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n"
    );
}

#[test]
fn delete_before_insert_tie_order() {
    assert_eq!(
        check(&['a'], &['b']),
        vec![Edit::Delete { a: 0 }, Edit::Insert { b: 0 }]
    );
    // Every change run lists its deletions first, on many random cases.
    let mut rng = Lcg(42);
    for _ in 0..100 {
        let a: Vec<u64> = (0..rng.below(20)).map(|_| rng.below(3)).collect();
        let b: Vec<u64> = (0..rng.below(20)).map(|_| rng.below(3)).collect();
        let edits = check(&a, &b);
        for w in edits.windows(2) {
            assert!(
                !matches!((w[0], w[1]), (Edit::Insert { .. }, Edit::Delete { .. })),
                "insert before delete in {edits:?}"
            );
        }
    }
    // Deterministic: same input, same script.
    let a: Vec<char> = "ABCABBA".chars().collect();
    let b: Vec<char> = "CBABAC".chars().collect();
    assert_eq!(diff(&a, &b), diff(&a, &b));
}

#[test]
fn unicode_lines() {
    let a = "héllo\n世界\n🦀 crab\nend\n";
    let b = "héllo\n世界!\n🦀 crab\nend\n";
    let hunks = unified(a, b, 1).unwrap();
    assert_eq!(
        render_unified(&hunks),
        "@@ -1,3 +1,3 @@\n héllo\n-世界\n+世界!\n 🦀 crab\n"
    );
}

#[test]
fn crlf_is_distinct_content() {
    let edits = diff_lines("a\r\nb\n", "a\nb\n");
    assert_eq!(
        edits,
        vec![
            Edit::Delete { a: 0 },
            Edit::Insert { b: 0 },
            Edit::Equal { a: 1, b: 1 }
        ]
    );
    let hunks = unified("a\r\n", "a\n", 0).unwrap();
    assert_eq!(hunks[0].lines[0], ('-', "a\r\n".to_string()));
}

#[test]
fn large_equal_input_with_one_change_is_fast() {
    let a = numbered(200_000);
    let b = a.replace("l100000\n", "changed\n");
    let start = Instant::now();
    let hunks = unified(&a, &b, 3).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(hunks.len(), 1);
    assert_eq!((hunks[0].a_start, hunks[0].a_len), (99_997, 7));
    assert!(elapsed.as_millis() < 100, "took {elapsed:?}");

    let xs: Vec<u32> = (0..500_000).collect();
    let mut ys = xs.clone();
    ys[250_000] = u32::MAX;
    let start = Instant::now();
    assert_eq!(edit_distance(&xs, &ys), 2);
    assert!(
        start.elapsed().as_millis() < 100,
        "took {:?}",
        start.elapsed()
    );
}

#[test]
fn context_too_large_is_rejected() {
    assert_eq!(
        unified("a\n", "b\n", MAX_CONTEXT + 1),
        Err(DiffError::ContextTooLarge)
    );
    assert_eq!(
        unified("a\n", "b\n", usize::MAX),
        Err(DiffError::ContextTooLarge)
    );
    // The limit itself is accepted and clamps to the file.
    let h = unified("a\nb\n", "a\nc\n", MAX_CONTEXT).unwrap();
    assert_eq!((h[0].a_start, h[0].a_len), (1, 2));
}

#[test]
fn input_too_large_is_rejected() {
    let big = vec![0u8; MAX_INPUT_LEN + 1];
    assert_eq!(try_diff(&big, &[]), Err(DiffError::InputTooLarge));
    assert_eq!(try_diff(&[], &big), Err(DiffError::InputTooLarge));
    let ok = vec![0u8; 3];
    assert_eq!(try_diff(&ok, &ok).map(|e| e.len()), Ok(3));
    let text = "\n".repeat(MAX_INPUT_LEN + 1);
    assert_eq!(unified(&text, "", 3), Err(DiffError::InputTooLarge));
    assert!(!DiffError::InputTooLarge.to_string().is_empty());
}
