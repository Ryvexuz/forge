use code_editor::indent_detect::{
    DetectOptions, IndentDetectError, IndentStyle, LineEnding, detect, reindent,
};

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn detects_tab_indented_code() {
    let text = "fn main() {\n\tlet x = 1;\n\tif x > 0 {\n\t\twork();\n\t}\n}\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Tabs);
    assert_close(report.confidence, 1.0);
    assert_eq!(report.lines_considered, 6);
    assert_eq!(report.line_ending, LineEnding::Lf);
    assert!(report.inconsistent_lines.is_empty());
}

#[test]
fn detects_two_space_indented_code() {
    let text = "fn main() {\n  let x = 1;\n  if x > 0 {\n    work();\n  }\n}\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(2));
    assert_close(report.confidence, 1.0);
    assert_eq!(report.width_histogram[2], 4);
    assert!(report.inconsistent_lines.is_empty());
}

#[test]
fn detects_four_space_indented_code() {
    let text = "fn main() {\n    let x = 1;\n    if x > 0 {\n        work();\n    }\n}\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(4));
    assert_close(report.confidence, 1.0);
    assert_eq!(report.width_histogram[4], 4);
    assert!(report.inconsistent_lines.is_empty());
}

#[test]
fn detects_eight_space_indented_code() {
    let text = "fn main() {\n        let x = 1;\n        let y = 2;\n        let z = 3;\n}\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(8));
    assert_close(report.confidence, 1.0);
    assert_eq!(report.width_histogram[8], 2);
    assert!(report.inconsistent_lines.is_empty());
}

#[test]
fn detects_mixed_tabs_and_spaces_with_counts() {
    let text = "fn main() {\n\tlet a = 1;\n\tlet b = 2;\n    let c = 3;\n\tlet d = 4;\n}\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Mixed { tabs: 3, spaces: 1 });
    assert_close(report.confidence, 0.75);
    assert_eq!(report.inconsistent_lines, vec![3]);
}

#[test]
fn detects_mixed_within_single_line() {
    let text = "fn main() {\n\t  let a = 1;\n\t  let b = 2;\n\t  let c = 3;\n}\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Mixed { tabs: 3, spaces: 3 });
    assert_close(report.confidence, 0.5);
    assert_eq!(report.inconsistent_lines, vec![1, 2, 3]);
}

#[test]
fn crlf_input_matches_lf_style_result() {
    let lf = "fn main() {\n    let a = 1;\n    if a == 1 {\n        run();\n    }\n}\n";
    let crlf =
        "fn main() {\r\n    let a = 1;\r\n    if a == 1 {\r\n        run();\r\n    }\r\n}\r\n";
    let opts = DetectOptions::default();
    let r_lf = detect(lf, &opts).unwrap();
    let r_crlf = detect(crlf, &opts).unwrap();
    assert_eq!(r_lf.style, r_crlf.style);
    assert_close(r_lf.confidence, r_crlf.confidence);
    assert_eq!(r_lf.lines_considered, r_crlf.lines_considered);
    assert_eq!(r_lf.width_histogram, r_crlf.width_histogram);
    assert_eq!(r_lf.inconsistent_lines, r_crlf.inconsistent_lines);
    assert_eq!(r_lf.line_ending, LineEnding::Lf);
    assert_eq!(r_crlf.line_ending, LineEnding::CrLf);
}

#[test]
fn detects_all_line_ending_variants() {
    let opts = DetectOptions::default();
    assert_eq!(detect("a\nb\n", &opts).unwrap().line_ending, LineEnding::Lf);
    assert_eq!(
        detect("a\r\nb\r\n", &opts).unwrap().line_ending,
        LineEnding::CrLf
    );
    assert_eq!(detect("a\rb\r", &opts).unwrap().line_ending, LineEnding::Cr);
    assert_eq!(
        detect("a\nb\r\nc\r", &opts).unwrap().line_ending,
        LineEnding::Mixed
    );
    assert_eq!(detect("", &opts).unwrap().line_ending, LineEnding::None);
    assert_eq!(
        detect("single line", &opts).unwrap().line_ending,
        LineEnding::None
    );
}

#[test]
fn blank_and_whitespace_only_lines_are_ignored() {
    let text = "fn f() {\n\n    a();\n   \n\t\n    b();\n    c();\n\n}\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(4));
    assert_eq!(report.lines_considered, 5);
    assert!(report.inconsistent_lines.is_empty());
}

#[test]
fn too_few_indented_lines_returns_default_with_zero_confidence() {
    let text = "fn f() {\n  a();\n  b();\n}\n";
    let opts = DetectOptions {
        max_lines: 100,
        min_lines: 3,
        default_width: 4,
    };
    let report = detect(text, &opts).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(4));
    assert_close(report.confidence, 0.0);
    assert_eq!(report.lines_considered, 4);
}

#[test]
fn tie_between_two_and_four_prefers_two() {
    // Transitions: 0->2 (2), 2->2 (0), 2->0 (2), 0->4 (4), 4->4 (0), 4->0 (4)
    let text = "a\n  b\n  c\nd\n    e\n    f\ng\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.width_histogram[2], 2);
    assert_eq!(report.width_histogram[4], 2);
    assert_eq!(report.style, IndentStyle::Spaces(2));
    assert_close(report.confidence, 0.5);
}

#[test]
fn max_lines_truncates_analysis() {
    let text = "fn a() {\n  x();\n  y();\n  z();\n}\n\tbad1\n\tbad2\n\tbad3\n\tbad4\n";
    let opts = DetectOptions {
        max_lines: 5,
        min_lines: 3,
        default_width: 4,
    };
    let report = detect(text, &opts).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(2));
    assert_eq!(report.lines_considered, 5);
    assert!(report.inconsistent_lines.is_empty());
}

#[test]
fn inconsistent_lines_use_zero_based_indices() {
    let text = "fn f() {\n    a();\n   b();\n    c();\n     d();\n}\n";
    let report = detect(text, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(4));
    assert_eq!(report.inconsistent_lines, vec![2, 4]);
}

#[test]
fn confidence_is_always_within_unit_interval() {
    let samples = [
        "",
        "a\n",
        "fn f() {\n    a();\n    b();\n    c();\n}\n",
        "fn f() {\n\ta();\n\tb();\n\tc();\n}\n",
        "fn f() {\n\ta();\n  b();\n    c();\n\td();\n}\n",
        "a\n  b\n   c\n     d\n      e\n",
        "a\n     b\n     c\n     d\n",
    ];
    let opts = DetectOptions::default();
    for sample in samples {
        let report = detect(sample, &opts).unwrap();
        assert!(report.confidence.is_finite());
        assert!((0.0..=1.0).contains(&report.confidence));
    }
}

#[test]
fn reindent_tabs_to_spaces_four() {
    let input = "fn main() {\n\tlet x = 1;\n\t{\n\t\twork();\n\t}\n}\n";
    let expected = "fn main() {\n    let x = 1;\n    {\n        work();\n    }\n}\n";
    let out = reindent(input, IndentStyle::Tabs, IndentStyle::Spaces(4)).unwrap();
    assert_eq!(out, expected);
}

#[test]
fn reindent_spaces_two_to_tabs() {
    let input = "fn main() {\n  let x = 1;\n  {\n    work();\n  }\n}\n";
    let expected = "fn main() {\n\tlet x = 1;\n\t{\n\t\twork();\n\t}\n}\n";
    let out = reindent(input, IndentStyle::Spaces(2), IndentStyle::Tabs).unwrap();
    assert_eq!(out, expected);
}

#[test]
fn reindent_spaces_two_to_spaces_four() {
    let input = "a\n  b\n    c\n";
    let expected = "a\n    b\n        c\n";
    let out = reindent(input, IndentStyle::Spaces(2), IndentStyle::Spaces(4)).unwrap();
    assert_eq!(out, expected);
}

#[test]
fn reindent_preserves_crlf_and_mixed_endings_exactly() {
    let input = "a\r\n  b\r\n    c\nd\re";
    let out = reindent(input, IndentStyle::Spaces(2), IndentStyle::Tabs).unwrap();
    assert_eq!(out, "a\r\n\tb\r\n\t\tc\nd\re");
    assert_eq!(out.as_bytes(), b"a\r\n\tb\r\n\t\tc\nd\re");
}

#[test]
fn reindent_leaves_inner_whitespace_untouched() {
    let input = "  let s = \"a\t\tb    c\";  // keep  spaces\tinside\n";
    let out = reindent(input, IndentStyle::Spaces(2), IndentStyle::Tabs).unwrap();
    assert_eq!(out, "\tlet s = \"a\t\tb    c\";  // keep  spaces\tinside\n");
}

#[test]
fn reindent_round_trip_restores_original() {
    let tabs_orig = "fn f() {\r\n\tlet x = 1;\r\n\tif x == 1 {\r\n\t\tgo();\r\n\t}\r\n}\r\n";
    let spaced = reindent(tabs_orig, IndentStyle::Tabs, IndentStyle::Spaces(4)).unwrap();
    let back_to_tabs = reindent(&spaced, IndentStyle::Spaces(4), IndentStyle::Tabs).unwrap();
    assert_eq!(back_to_tabs, tabs_orig);

    let spaces_orig = "fn f() {\n  let x = 1;\n    let y = 2;\n}\n";
    let tabbed = reindent(spaces_orig, IndentStyle::Spaces(2), IndentStyle::Tabs).unwrap();
    let back_to_spaces = reindent(&tabbed, IndentStyle::Tabs, IndentStyle::Spaces(2)).unwrap();
    assert_eq!(back_to_spaces, spaces_orig);
}

#[test]
fn reindent_rejects_mixed_source_and_target() {
    let mixed = IndentStyle::Mixed { tabs: 1, spaces: 2 };
    assert_eq!(
        reindent("  a\n", mixed, IndentStyle::Tabs),
        Err(IndentDetectError::AmbiguousStyle)
    );
    assert_eq!(
        reindent("\ta\n", IndentStyle::Tabs, mixed),
        Err(IndentDetectError::AmbiguousStyle)
    );
}

#[test]
fn reindent_rejects_invalid_space_widths() {
    assert_eq!(
        reindent("a\n", IndentStyle::Spaces(0), IndentStyle::Tabs),
        Err(IndentDetectError::InvalidWidth(0))
    );
    assert_eq!(
        reindent("a\n", IndentStyle::Tabs, IndentStyle::Spaces(0)),
        Err(IndentDetectError::InvalidWidth(0))
    );
    assert_eq!(
        reindent("a\n", IndentStyle::Spaces(9), IndentStyle::Tabs),
        Err(IndentDetectError::InvalidWidth(9))
    );
}

#[test]
fn detect_rejects_invalid_options() {
    let bad_width = DetectOptions {
        default_width: 9,
        ..DetectOptions::default()
    };
    assert!(matches!(
        detect("", &bad_width),
        Err(IndentDetectError::InvalidOptions(_))
    ));

    let zero_width = DetectOptions {
        default_width: 0,
        ..DetectOptions::default()
    };
    assert!(matches!(
        detect("", &zero_width),
        Err(IndentDetectError::InvalidOptions(_))
    ));

    let zero_max = DetectOptions {
        max_lines: 0,
        ..DetectOptions::default()
    };
    assert!(matches!(
        detect("", &zero_max),
        Err(IndentDetectError::InvalidOptions(_))
    ));
}

#[test]
fn empty_text_returns_none_line_ending_and_default_width() {
    let opts = DetectOptions {
        default_width: 2,
        ..DetectOptions::default()
    };
    let report = detect("", &opts).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(2));
    assert_close(report.confidence, 0.0);
    assert_eq!(report.lines_considered, 0);
    assert_eq!(report.width_histogram, [0; 9]);
    assert_eq!(report.line_ending, LineEnding::None);
    assert!(report.inconsistent_lines.is_empty());
}

#[test]
fn min_lines_zero_with_no_indented_lines_returns_default_width() {
    let opts = DetectOptions {
        max_lines: 100,
        min_lines: 0,
        default_width: 2,
    };

    let empty = detect("", &opts).unwrap();
    assert_eq!(empty.style, IndentStyle::Spaces(2));
    assert_close(empty.confidence, 0.0);
    assert_eq!(empty.lines_considered, 0);
    assert_eq!(empty.line_ending, LineEnding::None);
    assert!(empty.inconsistent_lines.is_empty());
    assert_eq!(reindent("", empty.style, IndentStyle::Tabs).unwrap(), "");

    let unindented_text = "alpha\nbeta\ngamma\n";
    let unindented = detect(unindented_text, &opts).unwrap();
    assert_eq!(unindented.style, IndentStyle::Spaces(2));
    assert_close(unindented.confidence, 0.0);
    assert_eq!(unindented.lines_considered, 3);
    assert_eq!(unindented.line_ending, LineEnding::Lf);
    assert!(unindented.inconsistent_lines.is_empty());
    assert_eq!(
        reindent(unindented_text, unindented.style, IndentStyle::Tabs).unwrap(),
        unindented_text
    );
}

#[test]
fn unicode_content_after_indent_is_preserved() {
    let input = "fn greet() {\n  let msg = \"こんにちは 🚀 café\";\n    let pi = \"π ≈ 3.14\";\n  let end = \"αβγ\";\n}\n";
    let report = detect(input, &DetectOptions::default()).unwrap();
    assert_eq!(report.style, IndentStyle::Spaces(2));

    let converted = reindent(input, IndentStyle::Spaces(2), IndentStyle::Tabs).unwrap();
    assert_eq!(
        converted,
        "fn greet() {\n\tlet msg = \"こんにちは 🚀 café\";\n\t\tlet pi = \"π ≈ 3.14\";\n\tlet end = \"αβγ\";\n}\n"
    );
}

#[test]
fn detect_and_reindent_are_deterministic() {
    let text = "fn f() {\r\n    let a = 1;\r\n   let b = 2;\r\n    let c = 3;\r\n        let d = 4;\r\n}\r\n";
    let opts = DetectOptions::default();
    let first = detect(text, &opts).unwrap();
    let reindented_first = reindent(text, IndentStyle::Spaces(4), IndentStyle::Tabs).unwrap();
    for _ in 0..10 {
        let next = detect(text, &opts).unwrap();
        assert_eq!(first, next);
        let reindented_next = reindent(text, IndentStyle::Spaces(4), IndentStyle::Tabs).unwrap();
        assert_eq!(reindented_first, reindented_next);
    }
}

#[test]
fn error_display_and_std_error_trait_work() {
    let errors: Vec<Box<dyn std::error::Error>> = vec![
        Box::new(IndentDetectError::InvalidOptions("bad")),
        Box::new(IndentDetectError::AmbiguousStyle),
        Box::new(IndentDetectError::InvalidWidth(0)),
    ];
    for err in errors {
        assert!(!err.to_string().is_empty());
    }
}
