use std::collections::BTreeMap;

use debugger_profiler::flame_fold::{FoldError, FoldedProfile, parse_folded};

fn stack(frames: &[&str]) -> Vec<String> {
    frames.iter().map(|f| (*f).to_owned()).collect()
}

fn counts(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
}

fn assert_invariants(profile: &FoldedProfile) {
    let reparsed = parse_folded(&profile.to_folded()).expect("own output parses");
    assert_eq!(&reparsed, profile, "round trip");
    let self_counts = profile.self_counts();
    let self_sum: u64 = self_counts.values().sum();
    assert_eq!(self_sum, profile.total(), "self counts sum to total");
    let inclusive = profile.inclusive_counts();
    for (frame, &self_count) in &self_counts {
        assert!(
            inclusive[frame] >= self_count,
            "inclusive >= self for {frame}"
        );
    }
    for &count in inclusive.values() {
        assert!(count <= profile.total());
    }
    assert!(profile.stacks().values().all(|&c| c > 0));
}

#[test]
fn single_line_parses() {
    let p = parse_folded("main;solve;cg_iter 42\n").unwrap();
    assert_eq!(p.stacks().len(), 1);
    assert_eq!(p.stacks()[&stack(&["main", "solve", "cg_iter"])], 42);
    assert_eq!(p.total(), 42);
    assert_invariants(&p);
}

#[test]
fn single_line_without_trailing_newline() {
    let p = parse_folded("a;b 7").unwrap();
    assert_eq!(p.to_folded(), "a;b 7\n");
}

#[test]
fn duplicate_stacks_aggregate() {
    let p = parse_folded("a;b 3\na;c 1\na;b 4\n").unwrap();
    assert_eq!(p.stacks()[&stack(&["a", "b"])], 7);
    assert_eq!(p.stacks()[&stack(&["a", "c"])], 1);
    assert_eq!(p.total(), 8);
    assert_eq!(p.to_folded(), "a;b 7\na;c 1\n");
}

#[test]
fn crlf_line_endings_are_tolerated() {
    let lf = parse_folded("a;b 3\na 2\n").unwrap();
    let crlf = parse_folded("a;b 3\r\na 2\r\n").unwrap();
    assert_eq!(lf, crlf);
    assert!(!crlf.to_folded().contains('\r'));
}

#[test]
fn blank_lines_are_skipped_and_line_numbers_stay_one_based() {
    let p = parse_folded("\n\na 1\n   \n\r\n\tb 2\n\n").unwrap();
    assert_eq!(p.total(), 3);
    assert_eq!(
        parse_folded("\n\na 1\n\nb x\n"),
        Err(FoldError::BadCount(5))
    );
}

#[test]
fn frames_may_contain_spaces_and_count_is_last_token() {
    let p = parse_folded("main;operator new(unsigned long);Foo::bar baz  12\n").unwrap();
    let key = stack(&["main", "operator new(unsigned long)", "Foo::bar baz"]);
    assert_eq!(p.stacks()[&key], 12);
    assert_eq!(
        p.to_folded(),
        "main;operator new(unsigned long);Foo::bar baz 12\n"
    );
    assert_invariants(&p);
}

#[test]
fn tab_separated_count_is_accepted() {
    let p = parse_folded("a;b\t5\n").unwrap();
    assert_eq!(p.stacks()[&stack(&["a", "b"])], 5);
}

#[test]
fn missing_count_is_an_error() {
    assert_eq!(parse_folded("a;b;c\n"), Err(FoldError::MissingCount(1)));
    assert_eq!(
        parse_folded("a 1\nlonely\n"),
        Err(FoldError::MissingCount(2))
    );
}

#[test]
fn non_numeric_counts_are_errors() {
    for bad in [
        "a x", "a 1.5", "a 1e3", "a +5", "a 0x10", "a 1_000", "a NaN", "a inf", "a ٣",
    ] {
        assert_eq!(parse_folded(bad), Err(FoldError::BadCount(1)), "{bad:?}");
    }
}

#[test]
fn negative_count_is_an_error() {
    assert_eq!(parse_folded("a;b -3\n"), Err(FoldError::BadCount(1)));
    assert_eq!(parse_folded("ok 1\na;b -0\n"), Err(FoldError::BadCount(2)));
}

#[test]
fn count_above_u64_max_is_overflow() {
    let max = parse_folded(&format!("a {}\n", u64::MAX)).unwrap();
    assert_eq!(max.total(), u64::MAX);
    assert_eq!(
        parse_folded("a 18446744073709551616\n"),
        Err(FoldError::Overflow(1))
    );
}

#[test]
fn aggregate_overflow_while_parsing_is_an_error() {
    let text = format!("a {}\nb 1\n", u64::MAX);
    assert_eq!(parse_folded(&text), Err(FoldError::Overflow(2)));
    let text = format!("a {}\na 1\n", u64::MAX);
    assert_eq!(parse_folded(&text), Err(FoldError::Overflow(2)));
}

#[test]
fn overflow_on_merge_fails_closed() {
    let mut left = FoldedProfile::new();
    left.add(&["a"], u64::MAX - 1).unwrap();
    let before = left.clone();
    let mut right = FoldedProfile::new();
    right.add(&["b"], 2).unwrap();
    assert_eq!(left.merge(&right), Err(FoldError::Overflow(0)));
    assert_eq!(left, before, "failed merge leaves profile unchanged");

    let mut same = FoldedProfile::new();
    same.add(&["a"], 2).unwrap();
    assert_eq!(left.merge(&same), Err(FoldError::Overflow(0)));
    assert_eq!(left, before);
}

#[test]
fn overflow_on_add_fails_closed() {
    let mut p = FoldedProfile::new();
    p.add(&["a"], u64::MAX).unwrap();
    assert_eq!(p.add(&["a"], 1), Err(FoldError::Overflow(0)));
    assert_eq!(p.add(&["b"], 1), Err(FoldError::Overflow(0)));
    assert_eq!(p.total(), u64::MAX);
    assert_eq!(p.stacks().len(), 1);
}

#[test]
fn empty_frames_are_errors() {
    assert_eq!(parse_folded("a;;b 1\n"), Err(FoldError::EmptyFrame(1)));
    assert_eq!(parse_folded(";a 1\n"), Err(FoldError::EmptyFrame(1)));
    assert_eq!(
        parse_folded("ok 1\na; ;b 1\n"),
        Err(FoldError::EmptyFrame(2))
    );
    assert_eq!(parse_folded("a; 1\n"), Err(FoldError::EmptyFrame(1)));

    let mut p = FoldedProfile::new();
    assert_eq!(p.add(&["a", "", "b"], 1), Err(FoldError::EmptyFrame(0)));
    assert_eq!(p.add(&["  "], 1), Err(FoldError::EmptyFrame(0)));
    assert_eq!(p.add(&[], 1), Err(FoldError::EmptyLine(0)));
    assert!(p.is_empty());
}

#[test]
fn add_rejects_frames_that_cannot_round_trip() {
    let mut p = FoldedProfile::new();
    for bad in ["a;b", "a\nb", "a\rb", " lead", "trail "] {
        assert_eq!(
            p.add(&["root", bad], 1),
            Err(FoldError::InvalidFrame(0)),
            "{bad:?}"
        );
    }
    assert!(p.is_empty());
}

#[test]
fn round_trip_preserves_profile() {
    let text = "z 1\nmain;a;b 10\nmain;a 5\nmain;a;b 2\nmain;c d;e 3\n";
    let p = parse_folded(text).unwrap();
    let out = p.to_folded();
    let again = parse_folded(&out).unwrap();
    assert_eq!(again, p);
    assert_eq!(again.to_folded(), out);
    assert_invariants(&p);
}

#[test]
fn self_and_inclusive_counts_with_recursion() {
    let p = parse_folded("main;fib;fib;fib 6\nmain;fib 2\nmain;io 3\nmain 1\n").unwrap();
    assert_eq!(
        p.self_counts(),
        counts(&[("fib", 8), ("io", 3), ("main", 1)])
    );
    // `fib` recurses three deep but is counted once per stack.
    assert_eq!(
        p.inclusive_counts(),
        counts(&[("fib", 8), ("io", 3), ("main", 12)])
    );
    assert_eq!(p.total(), 12);
    assert_invariants(&p);
}

#[test]
fn indirect_recursion_counted_once_per_stack() {
    let p = parse_folded("a;b;a;b;c 4\n").unwrap();
    assert_eq!(
        p.inclusive_counts(),
        counts(&[("a", 4), ("b", 4), ("c", 4)])
    );
    assert_eq!(p.self_counts(), counts(&[("c", 4)]));
}

#[test]
fn filter_prefix_keeps_matching_stacks_whole() {
    let p =
        parse_folded("main;solve;cg 5\nmain;solve 2\nmain;io 3\nmainx;solve 7\nsolve 1\n").unwrap();
    let f = p.filter_prefix(&["main", "solve"]);
    assert_eq!(f.to_folded(), "main;solve 2\nmain;solve;cg 5\n");
    assert_eq!(f.total(), 7);
    assert_invariants(&f);

    assert_eq!(p.filter_prefix(&[]), p);
    assert!(
        p.filter_prefix(&["main", "solve", "cg", "deeper"])
            .is_empty()
    );
    assert!(p.filter_prefix(&["nope"]).is_empty());
    assert_eq!(p.filter_prefix(&["main"]).total(), 10);
}

#[test]
fn merge_is_commutative_and_sums() {
    let a = parse_folded("x;y 3\nx 1\nshared 4\n").unwrap();
    let b = parse_folded("shared 6\nq;r 2\n").unwrap();
    let mut ab = a.clone();
    ab.merge(&b).unwrap();
    let mut ba = b.clone();
    ba.merge(&a).unwrap();
    assert_eq!(ab, ba);
    assert_eq!(ab.to_folded(), ba.to_folded());
    assert_eq!(ab.total(), a.total() + b.total());
    assert_eq!(ab.stacks()[&stack(&["shared"])], 10);
    assert_invariants(&ab);
}

#[test]
fn merge_with_empty_is_identity() {
    let a = parse_folded("x;y 3\n").unwrap();
    let mut m = a.clone();
    m.merge(&FoldedProfile::new()).unwrap();
    assert_eq!(m, a);
    let mut e = FoldedProfile::new();
    e.merge(&a).unwrap();
    assert_eq!(e, a);
}

#[test]
fn total_sums_all_samples() {
    assert_eq!(FoldedProfile::new().total(), 0);
    assert_eq!(parse_folded("").unwrap().total(), 0);
    let p = parse_folded("a 1\nb 2\nc;d 3\na 4\n").unwrap();
    assert_eq!(p.total(), 10);
}

#[test]
fn zero_counts_are_accepted_but_dropped() {
    let p = parse_folded("a 0\nb 2\nc;d 0\n").unwrap();
    assert_eq!(p.to_folded(), "b 2\n");
    assert_eq!(p.stacks().len(), 1);
    assert!(!p.self_counts().contains_key("a"));

    let mut q = FoldedProfile::new();
    q.add(&["z"], 0).unwrap();
    assert!(q.is_empty());
    assert_eq!(q.to_folded(), "");
    // Zero counts are still validated.
    assert_eq!(q.add(&["a", ""], 0), Err(FoldError::EmptyFrame(0)));
    assert_eq!(parse_folded("a;;b 0\n"), Err(FoldError::EmptyFrame(1)));
}

#[test]
fn unicode_frames_round_trip() {
    let text = "主函数;计算 3\nmain;naïve_sort;🦀 5\nmain;Ωmega 1\n";
    let p = parse_folded(text).unwrap();
    assert_eq!(p.stacks()[&stack(&["main", "naïve_sort", "🦀"])], 5);
    assert_eq!(p.self_counts()["🦀"], 5);
    assert_invariants(&p);
}

#[test]
fn output_order_is_byte_lexicographic_and_input_order_independent() {
    let lines = [
        "b;a 1", "a;b 2", "a!x 3", "A 4", "a 5", "é 6", "a;b;c 7", "_ 8",
    ];
    let forward = parse_folded(&lines.join("\n")).unwrap();
    let mut reversed_lines = lines;
    reversed_lines.reverse();
    let reversed = parse_folded(&reversed_lines.join("\r\n")).unwrap();
    assert_eq!(forward.to_folded(), reversed.to_folded());

    let out = forward.to_folded();
    let out_lines: Vec<&str> = out.lines().collect();
    let mut sorted = out_lines.clone();
    sorted.sort_unstable_by(|x, y| x.as_bytes().cmp(y.as_bytes()));
    assert_eq!(out_lines, sorted);
    assert_eq!(out, "A 4\n_ 8\na 5\na!x 3\na;b 2\na;b;c 7\nb;a 1\né 6\n");
}

#[test]
fn display_reports_line_numbers() {
    assert_eq!(
        FoldError::BadCount(3).to_string(),
        "line 3: count is not an unsigned integer"
    );
    assert!(FoldError::EmptyFrame(9).to_string().starts_with("line 9:"));
}

#[test]
fn large_synthetic_profile() {
    let mut text = String::new();
    let mut expected_total = 0u64;
    let mut manual = FoldedProfile::new();
    // Deterministic LCG so the profile is identical on every platform.
    let mut state = 0x2545_f491_4f6c_dd1du64;
    for i in 0..20_000u64 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let depth = 1 + (state >> 60) as usize;
        let frames: Vec<String> = (0..depth)
            .map(|d| format!("fn_{}", (state >> (d * 3)) % 7))
            .collect();
        let count = i % 13;
        expected_total += count;
        text.push_str(&format!("{} {count}\n", frames.join(";")));
        let refs: Vec<&str> = frames.iter().map(String::as_str).collect();
        manual.add(&refs, count).unwrap();
    }
    let parsed = parse_folded(&text).unwrap();
    assert_eq!(parsed, manual);
    assert_eq!(parsed.total(), expected_total);
    assert!(parsed.stacks().len() > 1_000);
    assert_invariants(&parsed);

    let rooted: u64 = (0..7)
        .map(|r| parsed.filter_prefix(&[&format!("fn_{r}")]).total())
        .sum();
    assert_eq!(rooted, parsed.total(), "root filters partition the profile");
}
