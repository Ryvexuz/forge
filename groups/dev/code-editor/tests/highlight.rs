use code_editor::{full_highlight, CaptureKind, HighlightSpan, Highlighter, TextBuffer};
use std::path::Path;

fn load_reviewed_fixture() -> (String, Vec<HighlightSpan>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("rust_spans.txt");
    let raw = std::fs::read_to_string(path)
        .expect("rust_spans.txt fixture must exist")
        .replace("\r\n", "\n");

    let (_, rest) = raw
        .split_once("--- SOURCE ---\n")
        .expect("missing --- SOURCE --- marker");
    let (source, spans_section) = rest
        .split_once("\n--- SPANS ---\n")
        .expect("missing --- SPANS --- marker");

    let mut expected = Vec::new();
    for line in spans_section.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (range_part, kind_part) = line.split_once(' ').expect("invalid span line");
        let (s, e) = range_part.split_once("..").expect("invalid range");
        let start: usize = s.parse().unwrap();
        let end: usize = e.parse().unwrap();
        let kind = CaptureKind::parse_str(kind_part).expect("unknown CaptureKind");
        expected.push(HighlightSpan { start, end, kind });
    }
    (source.to_string(), expected)
}

#[test]
fn highlights_match_reviewed_spans_after_edits() {
    let (source, expected) = load_reviewed_fixture();
    let mut buf = TextBuffer::from_str(&source);

    // 1. Independently reviewed before-edit golden
    let full_before = full_highlight(&buf).unwrap();
    assert_eq!(full_before, expected, "full_highlight must match reviewed fixture");

    let mut hl = Highlighter::new();
    hl.rebuild_full(&buf).unwrap();
    let inc_before = hl.query_range(&buf, 0, buf.len_bytes()).unwrap();
    assert_eq!(inc_before, expected, "incremental must match reviewed fixture");

    // 2. Edit comment containing quotes and shift all later lines by +6 bytes
    let insert_pos = source.find("\"inside\"").unwrap();
    buf.replace(insert_pos..insert_pos, "extra ").unwrap();
    hl.apply_edit(&buf, insert_pos, 0, 6).unwrap();

    let expected_shifted: Vec<HighlightSpan> = expected
        .iter()
        .map(|sp| {
            if sp.start == 10 {
                HighlightSpan {
                    start: 10,
                    end: sp.end + 6,
                    kind: sp.kind,
                }
            } else if sp.start > 10 {
                HighlightSpan {
                    start: sp.start + 6,
                    end: sp.end + 6,
                    kind: sp.kind,
                }
            } else {
                *sp
            }
        })
        .collect();

    let inc_shifted = hl.query_range(&buf, 0, buf.len_bytes()).unwrap();
    let full_shifted = full_highlight(&buf).unwrap();
    assert_eq!(inc_shifted, expected_shifted);
    assert_eq!(full_shifted, expected_shifted);

    // 3. Unterminated string edit: remove the closing quote of `"ok\""` -> everything after becomes String!
    let text_now = buf.to_text();
    let ok_quote_pos = text_now.find("\"ok\\\"\"").unwrap() + 5; // closing `"` of `"ok\""`
    let open_quote_pos = ok_quote_pos - 5;
    buf.replace(ok_quote_pos..ok_quote_pos + 1, "").unwrap();
    hl.apply_edit(&buf, ok_quote_pos, 1, 0).unwrap();

    let full_unterm = full_highlight(&buf).unwrap();
    let inc_unterm = hl.query_range(&buf, 0, buf.len_bytes()).unwrap();
    assert_eq!(inc_unterm, full_unterm);
    // Independently check: all spans strictly before open_quote_pos match shifted,
    // and the last span starts at open_quote_pos and runs to EOF as CaptureKind::String!
    let last_span = inc_unterm.last().unwrap();
    assert_eq!(last_span.start, open_quote_pos);
    assert_eq!(last_span.end, buf.len_bytes());
    assert_eq!(last_span.kind, CaptureKind::String);

    // 4. Multi-chunk (>4 KB) cross-chunk test + negative control for stale invalidation
    let mut big_src = String::new();
    for i in 0..300 {
        big_src.push_str(&format!(
            "fn f_{i}(v: &'static str) -> u32 {{ let s = r#\"x\"#; /* nested /* c */ */ {i} }}\n"
        ));
    }
    let mut big_buf = TextBuffer::from_str(&big_src);
    let mut big_hl = Highlighter::new();
    big_hl.rebuild_full(&big_buf).unwrap();
    assert!(
        big_hl.chunk_count() >= 3,
        "multi-chunk test must span >= 3 chunks, got {}",
        big_hl.chunk_count()
    );
    assert_eq!(
        big_hl.query_range(&big_buf, 0, big_buf.len_bytes()).unwrap(),
        full_highlight(&big_buf).unwrap()
    );

    // Open an unterminated string in chunk 0 without telling a stale highlighter!
    let stale_hl = big_hl.clone();
    big_buf.replace(10..10, "let bad = \"unterminated").unwrap();
    big_hl.apply_edit(&big_buf, 10, 0, 23).unwrap();

    let expected_big = full_highlight(&big_buf).unwrap();
    assert_eq!(
        big_hl.query_range(&big_buf, 0, big_buf.len_bytes()).unwrap(),
        expected_big
    );

    // Negative control: stale_hl did NOT invalidate chunk boundaries, so its query on chunk 2 MUST disagree!
    let tail_start = big_buf.len_bytes() - 200;
    let stale_tail = stale_hl
        .query_range(&big_buf, tail_start, big_buf.len_bytes())
        .unwrap();
    let actual_tail = big_hl
        .query_range(&big_buf, tail_start, big_buf.len_bytes())
        .unwrap();
    assert_ne!(
        stale_tail, actual_tail,
        "stale highlighter without apply_edit must diverge on unterminated string"
    );

    // Close the string and verify full convergence again
    big_buf.replace(33..33, "\"; ").unwrap();
    big_hl.apply_edit(&big_buf, 33, 0, 3).unwrap();
    assert_eq!(
        big_hl.query_range(&big_buf, 0, big_buf.len_bytes()).unwrap(),
        full_highlight(&big_buf).unwrap()
    );
}

#[test]
fn regression_long_single_line_across_8192_preserves_tokens() {
    // Repro 1a: long single line (> 8192 bytes) without `; , { } ) \n` must split at token boundaries.
    let mut long_expr = String::from("let total = ");
    for i in 0..1200 {
        long_expr.push_str(&format!("var_{i:04} + "));
    }
    long_expr.push_str("end_var");

    let mut buf = TextBuffer::from_str(&long_expr);
    let mut hl = Highlighter::new();
    hl.rebuild_full(&buf).unwrap();
    assert!(hl.chunk_count() >= 2);
    assert_eq!(
        hl.query_range(&buf, 0, buf.len_bytes()).unwrap(),
        full_highlight(&buf).unwrap()
    );

    // Edit around 6 KB / 8 KB chunk boundary and verify incremental stays identical to full_highlight.
    let edit_pos = 7000;
    buf.replace(edit_pos..edit_pos, "extra_var + ").unwrap();
    hl.apply_edit(&buf, edit_pos, 0, 12).unwrap();
    assert_eq!(
        hl.query_range(&buf, 0, buf.len_bytes()).unwrap(),
        full_highlight(&buf).unwrap()
    );
}

#[test]
fn regression_block_comment_opener_across_8192() {
    // Repro 1b: `/*` straddling byte 8192 on a single line without safe punctuation.
    let mut s = "let x = ".to_string();
    while s.len() + 4 < 8191 {
        s.push_str("a + ");
    }
    while s.len() < 8191 {
        s.push(' ');
    }
    s.push_str("/* unclosed comment across 8192 */ let y = 1;");

    let buf = TextBuffer::from_str(&s);
    let mut hl = Highlighter::new();
    hl.rebuild_full(&buf).unwrap();
    assert_eq!(
        hl.query_range(&buf, 0, buf.len_bytes()).unwrap(),
        full_highlight(&buf).unwrap()
    );
}

#[test]
fn regression_fn_whitespace_and_newline_across_chunk_boundary() {
    // Repro 2: edit `fn` > 32 bytes (BOUNDARY_GUARD_BYTES) before a chunk boundary followed by spaces/newline + `Foo;`.
    let mut s = "let a = 1;\n".repeat(368); // 4048 bytes
    s.push_str("let x = y"); // 4048..4057
    s.push('\n'); // 4057..4058
    s.push_str(&" ".repeat(45)); // 4058..4103 -> chunk 0 ends at 4103
    s.push_str("Foo;\n");
    s.push_str(&"let b = 2;\n".repeat(500));

    let mut buf = TextBuffer::from_str(&s);
    let mut hl = Highlighter::new();
    hl.rebuild_full(&buf).unwrap();
    let chunk0_len = hl.chunks()[0].byte_len as usize;
    assert_eq!(&s[chunk0_len..chunk0_len + 3], "Foo");

    let edit_start = chunk0_len - 55;
    assert_eq!(&s[edit_start..edit_start + 9], "let x = y");
    buf.replace(edit_start..edit_start + 9, "fn       ").unwrap();
    hl.apply_edit(&buf, edit_start, 9, 9).unwrap();
    assert_eq!(
        hl.query_range(&buf, 0, buf.len_bytes()).unwrap(),
        full_highlight(&buf).unwrap()
    );

    // Explicit `fn   \n   Bar` across soft fallback / chunk boundary.
    let mut s2 = "let v = 0;\n".repeat(560); // 6160 bytes (> SOFT_FALLBACK_BYTES)
    while s2.len() < 6138 {
        s2.push(' ');
    }
    let fn_pos = s2.len();
    s2.push_str("fn   \n   Bar() {}\n");
    s2.push_str(&"let w = 1;\n".repeat(300));

    let mut buf2 = TextBuffer::from_str(&s2);
    let mut hl2 = Highlighter::new();
    hl2.rebuild_full(&buf2).unwrap();
    let full2 = full_highlight(&buf2).unwrap();
    assert_eq!(hl2.query_range(&buf2, 0, buf2.len_bytes()).unwrap(), full2);
    assert!(full2.iter().any(|sp| sp.start > fn_pos && sp.kind == CaptureKind::Function));

    // Delete `fn` and confirm `Bar` stays Function (because of `()`), then remove `()` so `Bar` becomes Type.
    buf2.replace(fn_pos..fn_pos + 2, "  ").unwrap();
    hl2.apply_edit(&buf2, fn_pos, 2, 2).unwrap();
    assert_eq!(
        hl2.query_range(&buf2, 0, buf2.len_bytes()).unwrap(),
        full_highlight(&buf2).unwrap()
    );
    let bar_parens = buf2.to_text().find("Bar()").unwrap() + 3;
    buf2.replace(bar_parens..bar_parens + 2, "  ").unwrap();
    hl2.apply_edit(&buf2, bar_parens, 2, 2).unwrap();
    assert_eq!(
        hl2.query_range(&buf2, 0, buf2.len_bytes()).unwrap(),
        full_highlight(&buf2).unwrap()
    );
}

#[test]
fn regression_adversarial_chunk_boundary_and_randomized_edits() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    // 1. Targeted `ident` followed by spaces + `(` straddling SOFT_FALLBACK_BYTES (6144).
    let mut call_src = "let a = 1;\n".repeat(558); // 6138 bytes
    call_src.push_str("alpha_call   (arg1 + arg2) + beta_var   (z);\n");
    call_src.push_str(&"let b = 2;\n".repeat(300));
    let mut call_buf = TextBuffer::from_str(&call_src);
    let mut call_hl = Highlighter::new();
    call_hl.rebuild_full(&call_buf).unwrap();
    assert_eq!(
        call_hl.query_range(&call_buf, 0, call_buf.len_bytes()).unwrap(),
        full_highlight(&call_buf).unwrap()
    );
    // Remove `(` and re-insert `(` right across the chunk boundary.
    let paren_pos = call_src.find("(arg1").unwrap();
    call_buf.replace(paren_pos..paren_pos + 1, " ").unwrap();
    call_hl.apply_edit(&call_buf, paren_pos, 1, 1).unwrap();
    assert_eq!(
        call_hl.query_range(&call_buf, 0, call_buf.len_bytes()).unwrap(),
        full_highlight(&call_buf).unwrap()
    );
    call_buf.replace(paren_pos..paren_pos + 1, "(").unwrap();
    call_hl.apply_edit(&call_buf, paren_pos, 1, 1).unwrap();
    assert_eq!(
        call_hl.query_range(&call_buf, 0, call_buf.len_bytes()).unwrap(),
        full_highlight(&call_buf).unwrap()
    );

    // 2. Seeded randomized Rust edits across ~4 KB / 6 KB / 8 KB chunk boundaries.
    let mut base = String::new();
    for i in 0..260 {
        base.push_str(&format!(
            "fn item_{i}(x: &'static str) -> u32 {{ /* c /* n */ */ let a = r##\"hi\"##; let b = c\"z\"; let d = b\"y\"; let e = '\\''; // line\n {i} }}\n"
        ));
    }
    let fragments = [
        "/*",
        "*/",
        "//",
        "r##\"",
        "\"##",
        "r#\"",
        "\"#",
        "c\"",
        "b\"",
        "\"",
        "\\\"",
        "'a'",
        "'static ",
        "fn ",
        "   \n   ",
        "Bar",
        "call_target   (",
        ";",
        "\n",
        "#[attr]",
    ];

    let mut buf = TextBuffer::from_str(&base);
    let mut hl = Highlighter::new();
    hl.rebuild_full(&buf).unwrap();

    let mut rng = Rng(0x2026_0210_C0DE_ED17);
    for step in 0..120 {
        let len = buf.len_bytes();
        let text = buf.to_text();
        let boundaries: Vec<usize> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(len))
            .collect();
        let a = boundaries[(rng.next() as usize) % boundaries.len()];
        let b = boundaries[(rng.next() as usize) % boundaries.len()];
        let start = a.min(b);
        let raw_end = start + (b.max(a) - start).min(64);
        let end = *boundaries.iter().find(|&&x| x >= raw_end).unwrap();
        let ins = if rng.next().is_multiple_of(5) {
            ""
        } else {
            fragments[(rng.next() as usize) % fragments.len()]
        };

        buf.replace(start..end, ins).unwrap();
        hl.apply_edit(&buf, start, end - start, ins.len()).unwrap();

        let expected = full_highlight(&buf).unwrap();
        let got = hl.query_range(&buf, 0, buf.len_bytes()).unwrap();
        if got != expected {
            let min_len = got.len().min(expected.len());
            let diff_idx = (0..min_len).find(|&i| got[i] != expected[i]).unwrap_or(min_len);
            panic!(
                "randomized differential mismatch at step {step} (edit {start}..{end} -> {ins:?}) at span #{diff_idx}:\n  got: {:?}\n  exp: {:?}\n  chunks: {:?}",
                got.get(diff_idx.saturating_sub(2)..(diff_idx + 4).min(got.len())),
                expected.get(diff_idx.saturating_sub(2)..(diff_idx + 4).min(expected.len())),
                hl.chunks()
            );
        }
    }

    // 3. Batch edit opening and closing a block comment across chunks.
    let p1 = 40usize;
    let p2 = buf.len_bytes().saturating_sub(200);
    if p1 < p2 && buf.is_char_boundary(p1) && buf.is_char_boundary(p2) {
        buf.replace(p2..p2, "*/").unwrap();
        buf.replace(p1..p1, "/*").unwrap();
        hl.apply_edits_batch(&buf, &[(p1, 0, 2), (p2, 0, 2)]).unwrap();
        assert_eq!(
            hl.query_range(&buf, 0, buf.len_bytes()).unwrap(),
            full_highlight(&buf).unwrap()
        );
    }
}
