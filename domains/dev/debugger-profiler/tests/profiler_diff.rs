use debugger_profiler::{FrameDiff, ProfileDiff, StackProfiler};

fn extract_fill_rgb_for_title(svg: &str, needle: &str) -> (u8, u8, u8) {
    let marker = format!("<title>{needle}</title>");
    let start = svg
        .find(&marker)
        .unwrap_or_else(|| panic!("missing title {marker:?} in svg: {svg}"));
    let rest = &svg[start + marker.len()..];
    let fill_prefix = r#"fill="rgb("#;
    let fill_start = rest
        .find(fill_prefix)
        .unwrap_or_else(|| panic!("missing rgb fill after {marker:?}"))
        + fill_prefix.len();
    let fill_end = rest[fill_start..]
        .find(')')
        .expect("closing paren for rgb()");
    let parts: Vec<u8> = rest[fill_start..fill_start + fill_end]
        .split(',')
        .map(|s| s.parse::<u8>().expect("valid rgb channel"))
        .collect();
    assert_eq!(parts.len(), 3, "expected 3 rgb channels");
    (parts[0], parts[1], parts[2])
}

#[test]
fn folded_text_round_trip_preserves_total_and_function_totals() {
    let mut original = StackProfiler::new();
    original.record_sample(&["main", "solve", "assemble"], 300);
    original.record_sample(&["main", "solve", "cg_iter"], 500);
    original.record_sample(&["main", "solve", "cg_iter"], 200);
    original.record_sample(&["main", "io::flush"], 150);

    let folded = original.to_folded_text();
    let parsed = StackProfiler::from_folded_text(&folded).expect("valid folded text");

    assert_eq!(parsed.total_us, original.total_us);
    assert_eq!(parsed.function_totals(), original.function_totals());
    assert_eq!(parsed.to_folded_text(), folded);
}

#[test]
fn merge_folded_text_handles_comments_blanks_crlf_and_validates_atomically() {
    let mut profiler = StackProfiler::new();
    profiler.record_sample(&["main", "work"], 100);

    let input = "# header comment\r\n\r\n   # indented comment\r\nmain;work 50\r\n   \t  \r\nmain;io 25\r\n";
    let merged = profiler.merge_folded_text(input).expect("merge succeeds");
    assert_eq!(merged, 2);
    assert_eq!(profiler.total_us, 175);
    let totals = profiler.function_totals();
    assert_eq!(totals["main"].total_us, 175);
    assert_eq!(totals["work"].self_us, 150);
    assert_eq!(totals["io"].self_us, 25);

    let snapshot_folded = profiler.to_folded_text();
    let snapshot_total = profiler.total_us;
    let snapshot_totals = profiler.function_totals();

    let invalid_cases = [
        ("missing weight", "main;good 10\nmalformed_no_space\n"),
        ("zero weight", "main;good 10\nmain;zero 0\n"),
        ("non-numeric weight", "main;good 10\nmain;bad abc\n"),
        ("signed weight", "main;good 10\nmain;plus +10\n"),
        ("leading semicolon", "main;good 10\n;foo 10\n"),
        ("trailing semicolon", "main;good 10\nfoo; 10\n"),
        ("empty middle segment", "main;good 10\nfoo;;bar 10\n"),
        ("blank middle segment", "main;good 10\nfoo; ;bar 10\n"),
        (
            "entry overflow against self",
            &format!("main;other 5\nmain;work {}\n", u64::MAX - 100),
        ),
        (
            "total overflow against self",
            &format!("main;huge {}\n", u64::MAX),
        ),
        (
            "overflow within batch",
            &format!("main;dup {}\nmain;dup 1\n", u64::MAX),
        ),
    ];

    for (label, bad_input) in invalid_cases {
        let err = profiler
            .merge_folded_text(bad_input)
            .expect_err(&format!("expected error for case {label}"));
        assert!(!err.is_empty(), "empty error message for case {label}");
        assert_eq!(
            profiler.to_folded_text(),
            snapshot_folded,
            "folded state mutated on error for case {label}"
        );
        assert_eq!(
            profiler.total_us, snapshot_total,
            "total_us mutated on error for case {label}"
        );
        assert_eq!(
            profiler.function_totals(),
            snapshot_totals,
            "function_totals mutated on error for case {label}"
        );
    }
}

#[test]
fn top_self_and_top_total_sort_tie_break_and_limit() {
    let mut profiler = StackProfiler::new();
    profiler.record_sample(&["root", "mid_b", "leaf_z"], 200);
    profiler.record_sample(&["root", "mid_a", "leaf_a"], 200);
    profiler.record_sample(&["root", "hot"], 500);

    // Self time: hot=500, leaf_a=200, leaf_z=200, mid_a=0, mid_b=0, root=0
    let top_self_all = profiler.top_self(100);
    let self_names: Vec<&str> = top_self_all.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(
        self_names,
        vec!["hot", "leaf_a", "leaf_z", "mid_a", "mid_b", "root"]
    );
    assert_eq!(top_self_all[0].1.self_us, 500);
    assert_eq!(top_self_all[1].1.self_us, 200);
    assert_eq!(top_self_all[2].1.self_us, 200);

    assert!(profiler.top_self(0).is_empty());
    let top_self_3: Vec<String> = profiler.top_self(3).into_iter().map(|(s, _)| s).collect();
    assert_eq!(top_self_3, vec!["hot", "leaf_a", "leaf_z"]);

    // Total time: root=900, hot=500, leaf_a=200, leaf_z=200, mid_a=200, mid_b=200
    let top_total_all = profiler.top_total(99);
    let total_names: Vec<&str> = top_total_all.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(
        total_names,
        vec!["root", "hot", "leaf_a", "leaf_z", "mid_a", "mid_b"]
    );
    assert_eq!(top_total_all[0].1.total_us, 900);

    assert!(profiler.top_total(0).is_empty());
    let top_total_2: Vec<String> = profiler.top_total(2).into_iter().map(|(s, _)| s).collect();
    assert_eq!(top_total_2, vec!["root", "hot"]);
}

#[test]
fn diff_against_reports_added_removed_grown_shrunk_and_identical_frames() {
    let baseline = StackProfiler::from_folded_text(
        "\
main;same 100
main;grow 50
main;shrink 120
main;removed 80
",
    )
    .expect("valid baseline");

    let current = StackProfiler::from_folded_text(
        "\
main;same 100
main;grow 110
main;shrink 40
main;added 60
",
    )
    .expect("valid current");

    let diff: ProfileDiff = current.diff_against(&baseline);
    assert_eq!(diff.baseline_total_us, 350);
    assert_eq!(diff.current_total_us, 310);
    assert_eq!(diff.total_delta_us, -40);
    assert_eq!(diff.frames.len(), 6);

    assert_eq!(
        diff.frames["same"],
        FrameDiff {
            symbol: "same".to_string(),
            baseline_self_us: 100,
            current_self_us: 100,
            self_delta_us: 0,
            baseline_total_us: 100,
            current_total_us: 100,
            total_delta_us: 0,
        }
    );
    assert_eq!(diff.frames["grow"].self_delta_us, 60);
    assert_eq!(diff.frames["grow"].total_delta_us, 60);
    assert_eq!(diff.frames["shrink"].self_delta_us, -80);
    assert_eq!(diff.frames["shrink"].total_delta_us, -80);
    assert_eq!(diff.frames["added"].baseline_self_us, 0);
    assert_eq!(diff.frames["added"].current_self_us, 60);
    assert_eq!(diff.frames["added"].self_delta_us, 60);
    assert_eq!(diff.frames["removed"].baseline_self_us, 80);
    assert_eq!(diff.frames["removed"].current_self_us, 0);
    assert_eq!(diff.frames["removed"].self_delta_us, -80);
    assert_eq!(diff.frames["main"].self_delta_us, 0);
    assert_eq!(diff.frames["main"].total_delta_us, -40);

    // Exact i128 delta for extreme u64 values.
    let zero = StackProfiler::new();
    let max_prof =
        StackProfiler::from_folded_text(&format!("huge {}", u64::MAX)).expect("valid max");
    let up = max_prof.diff_against(&zero);
    assert_eq!(up.total_delta_us, i128::from(u64::MAX));
    assert_eq!(up.frames["huge"].self_delta_us, i128::from(u64::MAX));

    let down = zero.diff_against(&max_prof);
    assert_eq!(down.total_delta_us, -i128::from(u64::MAX));
    assert_eq!(down.frames["huge"].self_delta_us, -i128::from(u64::MAX));
}

#[test]
fn render_diff_flamegraph_svg_colors_deltas_escapes_xml_and_handles_empty() {
    let baseline = StackProfiler::from_folded_text(
        "\
main;same 100
main;grow 50
main;shrink 120
main;esc<T>&\"' 20
",
    )
    .expect("valid baseline");

    let current = StackProfiler::from_folded_text(
        "\
main;same 100
main;grow 110
main;shrink 40
main;esc<T>&\"' 50
main;added 60
",
    )
    .expect("valid current");

    let svg = current.render_diff_flamegraph_svg(&baseline, "Diff <A> & \"B\" 'C'", 900);
    assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
    assert!(svg.contains(">Diff &lt;A&gt; &amp; &quot;B&quot; &apos;C&apos;</text>"));
    assert!(!svg.contains("esc<T>"));
    assert_eq!(
        svg.matches('&').count(),
        svg.matches("&amp;").count()
            + svg.matches("&lt;").count()
            + svg.matches("&gt;").count()
            + svg.matches("&quot;").count()
            + svg.matches("&apos;").count()
    );

    let (sr, sg, sb) = extract_fill_rgb_for_title(&svg, "same (100 us, delta +0 us)");
    assert!(sr == sg && sg == sb, "unchanged should be neutral gray, got ({sr},{sg},{sb})");

    let (gr, gg, gb) = extract_fill_rgb_for_title(&svg, "grow (110 us, delta +60 us)");
    assert!(gr > gg && gr > gb, "growth should be red, got ({gr},{gg},{gb})");

    let (ar, ag, ab) = extract_fill_rgb_for_title(&svg, "added (60 us, delta +60 us)");
    assert!(ar > ag && ar > ab, "added frame should be red, got ({ar},{ag},{ab})");

    let (dr, dg, db) = extract_fill_rgb_for_title(&svg, "shrink (40 us, delta -80 us)");
    assert!(db > dr && db > dg, "reduction should be blue, got ({dr},{dg},{db})");

    let _ = extract_fill_rgb_for_title(
        &svg,
        "esc&lt;T&gt;&amp;&quot;&apos; (50 us, delta +30 us)",
    );

    let empty = StackProfiler::new();
    let empty_svg = empty.render_diff_flamegraph_svg(&baseline, "Empty Diff", 640);
    assert!(empty_svg.starts_with("<svg ") && empty_svg.ends_with("</svg>"));
    assert!(empty_svg.contains(">Empty Diff</text>"));
    assert!(!empty_svg.contains("<g><title>"));
}
