use std::time::Instant;

use agent_api::glob_match::{GlobError, GlobPattern, MAX_PATTERN_LEN, MatchOptions, glob_match};

#[test]
fn literal_exact_and_mismatch() {
    assert_eq!(glob_match("render/mesh/load", "render/mesh/load"), Ok(true));
    assert_eq!(
        glob_match("render/mesh/load", "render/mesh/save"),
        Ok(false)
    );
    assert_eq!(
        glob_match("render/mesh/load", "render/mesh/load/"),
        Ok(false)
    );
    assert_eq!(glob_match("render/mesh/load", "render/mesh"), Ok(false));
    assert_eq!(glob_match("render/mesh/load", ""), Ok(false));
    assert_eq!(glob_match("a", "a"), Ok(true));
    assert_eq!(glob_match("a", "b"), Ok(false));
}

#[test]
fn question_mark_matches_single_char() {
    assert_eq!(glob_match("a?c", "abc"), Ok(true));
    assert_eq!(glob_match("a?c", "a1c"), Ok(true));
    assert_eq!(glob_match("a?c", "ac"), Ok(false));
    assert_eq!(glob_match("a?c", "abbc"), Ok(false));
    assert_eq!(glob_match("???", "xyz"), Ok(true));
    assert_eq!(glob_match("???", "xy"), Ok(false));
    assert_eq!(glob_match("?", ""), Ok(false));
}

#[test]
fn question_mark_does_not_match_separator() {
    assert_eq!(glob_match("a?b", "a/b"), Ok(false));
    assert_eq!(glob_match("?", "/"), Ok(false));
    assert_eq!(glob_match("render?mesh", "render/mesh"), Ok(false));
    assert_eq!(glob_match("render/?/mesh", "render/x/mesh"), Ok(true));
    assert_eq!(glob_match("render/?/mesh", "render///mesh"), Ok(false));
}

#[test]
fn star_matches_empty_and_non_empty_within_segment() {
    assert_eq!(glob_match("a*b", "ab"), Ok(true));
    assert_eq!(glob_match("a*b", "axxxb"), Ok(true));
    assert_eq!(glob_match("render/*", "render/"), Ok(true));
    assert_eq!(glob_match("render/*", "render/mesh"), Ok(true));
    assert_eq!(glob_match("*render*", "render"), Ok(true));
    assert_eq!(glob_match("a*b*c", "abc"), Ok(true));
    assert_eq!(glob_match("a*b*c", "a11b22c"), Ok(true));
}

#[test]
fn star_stops_at_separator() {
    assert_eq!(glob_match("a*b", "a/b"), Ok(false));
    assert_eq!(glob_match("render/*", "render/mesh/load"), Ok(false));
    assert_eq!(glob_match("*", "a/b"), Ok(false));
    assert_eq!(glob_match("*", "abc"), Ok(true));
    assert_eq!(glob_match("*/*", "a/b"), Ok(true));
    assert_eq!(glob_match("*/*", "a/b/c"), Ok(false));
}

#[test]
fn double_star_crosses_separators() {
    assert_eq!(glob_match("**", ""), Ok(true));
    assert_eq!(glob_match("**", "a"), Ok(true));
    assert_eq!(glob_match("**", "a/b/c"), Ok(true));
    assert_eq!(glob_match("render/**", "render/"), Ok(true));
    assert_eq!(glob_match("render/**", "render/mesh"), Ok(true));
    assert_eq!(glob_match("render/**", "render/mesh/pbr/load"), Ok(true));
    assert_eq!(glob_match("render/**", "render"), Ok(false));
    assert_eq!(glob_match("a**b", "ab"), Ok(true));
    assert_eq!(glob_match("a**b", "a/x/y/b"), Ok(true));
}

#[test]
fn double_star_dir_glob_zero_and_many_segments() {
    assert_eq!(glob_match("a/**/b", "a/b"), Ok(true));
    assert_eq!(glob_match("a/**/b", "a/x/b"), Ok(true));
    assert_eq!(glob_match("a/**/b", "a/x/y/b"), Ok(true));
    assert_eq!(glob_match("a/**/b", "a//b"), Ok(true));
    assert_eq!(glob_match("a/**/b", "a/xb"), Ok(false));
    assert_eq!(glob_match("a/**/b", "ab"), Ok(false));
    assert_eq!(glob_match("a/**/b", "ax/b"), Ok(false));
    assert_eq!(glob_match("a/**/b", "a/b/c"), Ok(false));

    // Leading `**/` matches zero or more leading segments.
    assert_eq!(glob_match("**/b", "b"), Ok(true));
    assert_eq!(glob_match("**/b", "/b"), Ok(true));
    assert_eq!(glob_match("**/b", "a/b"), Ok(true));
    assert_eq!(glob_match("**/b", "a/x/y/b"), Ok(true));
    assert_eq!(glob_match("**/b", "xb"), Ok(false));

    // Repeated `/**/` segments.
    assert_eq!(glob_match("a/**/**/b", "a/b"), Ok(true));
    assert_eq!(glob_match("a/**/**/b", "a/x/b"), Ok(true));
    assert_eq!(glob_match("a/**/**/b", "a/xb"), Ok(false));
}

#[test]
fn character_classes_and_ranges() {
    assert_eq!(glob_match("[abc]", "a"), Ok(true));
    assert_eq!(glob_match("[abc]", "b"), Ok(true));
    assert_eq!(glob_match("[abc]", "c"), Ok(true));
    assert_eq!(glob_match("[abc]", "d"), Ok(false));
    assert_eq!(glob_match("[abc]", "ab"), Ok(false));

    assert_eq!(glob_match("[a-z]", "a"), Ok(true));
    assert_eq!(glob_match("[a-z]", "m"), Ok(true));
    assert_eq!(glob_match("[a-z]", "z"), Ok(true));
    assert_eq!(glob_match("[a-z]", "A"), Ok(false));
    assert_eq!(glob_match("[a-z]", "0"), Ok(false));

    assert_eq!(glob_match("v[0-9].[0-9]", "v3.9"), Ok(true));
    assert_eq!(glob_match("v[0-9].[0-9]", "va.9"), Ok(false));
    assert_eq!(glob_match("[a-z0-9_]", "_"), Ok(true));
    assert_eq!(glob_match("[a-z0-9_]", "7"), Ok(true));
    assert_eq!(glob_match("[a-z0-9_]", "-"), Ok(false));

    // Leading/trailing hyphen inside a class is literal.
    assert_eq!(glob_match("[-a]", "-"), Ok(true));
    assert_eq!(glob_match("[-a]", "a"), Ok(true));
    assert_eq!(glob_match("[a-]", "-"), Ok(true));
    assert_eq!(glob_match("[-]", "-"), Ok(true));
}

#[test]
fn negated_character_class() {
    assert_eq!(glob_match("[!a-z]", "A"), Ok(true));
    assert_eq!(glob_match("[!a-z]", "5"), Ok(true));
    assert_eq!(glob_match("[!a-z]", "a"), Ok(false));
    assert_eq!(glob_match("[!a-z]", "m"), Ok(false));
    assert_eq!(glob_match("[!a-z]", "z"), Ok(false));
    // Character classes do not match the configured separator.
    assert_eq!(glob_match("[!a-z]", "/"), Ok(false));
    assert_eq!(glob_match("a/[!0-9]/b", "a/x/b"), Ok(true));
    assert_eq!(glob_match("a/[!0-9]/b", "a/5/b"), Ok(false));
    assert_eq!(glob_match("a/[!0-9]/b", "a///b"), Ok(false));
}

#[test]
fn closing_bracket_first_in_class_is_literal() {
    assert_eq!(glob_match("[]]", "]"), Ok(true));
    assert_eq!(glob_match("[]]", "a"), Ok(false));

    assert_eq!(glob_match("[]a]", "]"), Ok(true));
    assert_eq!(glob_match("[]a]", "a"), Ok(true));
    assert_eq!(glob_match("[]a]", "b"), Ok(false));

    assert_eq!(glob_match("[!]]", "a"), Ok(true));
    assert_eq!(glob_match("[!]]", "]"), Ok(false));

    // Range starting with literal `]` (0x5D ..= 0x61 includes `]`, `^`, `_`, `` ` ``, `a`).
    assert_eq!(glob_match("[]-a]", "]"), Ok(true));
    assert_eq!(glob_match("[]-a]", "_"), Ok(true));
    assert_eq!(glob_match("[]-a]", "a"), Ok(true));
    assert_eq!(glob_match("[]-a]", "b"), Ok(false));
}

#[test]
fn escapes_match_metacharacters_literally() {
    assert_eq!(glob_match(r"\*", "*"), Ok(true));
    assert_eq!(glob_match(r"\*", "abc"), Ok(false));
    assert_eq!(glob_match(r"\?", "?"), Ok(true));
    assert_eq!(glob_match(r"\?", "a"), Ok(false));
    assert_eq!(glob_match(r"\[a\]", "[a]"), Ok(true));
    assert_eq!(glob_match(r"\[a\]", "a"), Ok(false));
    assert_eq!(glob_match(r"\\", r"\"), Ok(true));
    assert_eq!(glob_match(r"\*\*", "**"), Ok(true));
    assert_eq!(glob_match(r"\*\*", "a/b"), Ok(false));
    assert_eq!(glob_match(r"a\*b\?c", "a*b?c"), Ok(true));
    assert_eq!(glob_match(r"a\*b\?c", "axbyc"), Ok(false));
    // Escaped hyphen inside class is literal, not a range operator.
    assert_eq!(glob_match(r"[a\-z]", "-"), Ok(true));
    assert_eq!(glob_match(r"[a\-z]", "m"), Ok(false));
}

#[test]
fn unicode_scalar_values_with_question_mark_and_classes() {
    assert_eq!(glob_match("?", "é"), Ok(true));
    assert_eq!(glob_match("?", "🦀"), Ok(true));
    assert_eq!(glob_match("?", "中"), Ok(true));
    assert_eq!(glob_match("a?b", "a🦀b"), Ok(true));
    assert_eq!(glob_match("a??b", "a🦀b"), Ok(false));
    assert_eq!(glob_match("caf?/??", "café/日本"), Ok(true));
    assert_eq!(glob_match("[α-ω]", "λ"), Ok(true));
    assert_eq!(glob_match("[α-ω]", "a"), Ok(false));
    assert_eq!(glob_match("🦀/*/🚀", "🦀/日本語/🚀"), Ok(true));
}

#[test]
fn case_insensitive_matching() {
    let opts = MatchOptions {
        separator: Some('/'),
        case_insensitive: true,
    };

    let pat = GlobPattern::compile("Render/Mesh/*", opts).unwrap();
    assert!(pat.is_match("render/mesh/box"));
    assert!(pat.is_match("RENDER/MESH/BOX"));
    assert!(pat.is_match("ReNdEr/MeSh/SpHeRe"));
    assert!(!pat.is_match("render/light/sun"));

    // Character classes and ranges with case-insensitivity.
    let class_pat = GlobPattern::compile("[a-z][A-Z][!a-z]", opts).unwrap();
    assert!(class_pat.is_match("Ab1"));
    assert!(class_pat.is_match("aB9"));
    assert!(!class_pat.is_match("Abc"));
    assert!(!class_pat.is_match("AbC"));

    // Unicode case folding via `char::to_lowercase` on both sides.
    let unicode_pat = GlobPattern::compile("ÜBER/[α-ω]/Σ*", opts).unwrap();
    assert!(unicode_pat.is_match("über/Δ/σigma"));
    assert!(unicode_pat.is_match("Über/δ/ΣIGMA"));
    assert!(!unicode_pat.is_match("über/1/σigma"));

    // Case-insensitive `**` path glob.
    let dstar_pat = GlobPattern::compile("Agent/**/Shader", opts).unwrap();
    assert!(dstar_pat.is_match("agent/shader"));
    assert!(dstar_pat.is_match("AGENT/Render/PBR/SHADER"));
    assert!(!dstar_pat.is_match("agent/xshader"));
}

#[test]
fn separator_none_makes_star_and_double_star_equivalent() {
    let opts = MatchOptions {
        separator: None,
        case_insensitive: false,
    };

    let single = GlobPattern::compile("a*b", opts).unwrap();
    let double = GlobPattern::compile("a**b", opts).unwrap();
    let dir_single = GlobPattern::compile("a/*/b", opts).unwrap();
    let dir_double = GlobPattern::compile("a/**/b", opts).unwrap();

    for candidate in ["ab", "a/b", "a/x/y/b", "a//b", "ax/yb", "a/b/c", ""] {
        assert_eq!(
            single.is_match(candidate),
            double.is_match(candidate),
            "single vs double mismatch on {candidate:?}"
        );
        assert_eq!(
            dir_single.is_match(candidate),
            dir_double.is_match(candidate),
            "dir single vs double mismatch on {candidate:?}"
        );
    }

    assert!(single.is_match("a/x/y/b"));
    assert!(double.is_match("a/x/y/b"));
    // With separator None, `?` and `[!a]` also match `/`.
    let q = GlobPattern::compile("a?b", opts).unwrap();
    assert!(q.is_match("a/b"));
    let neg = GlobPattern::compile("a[!x]b", opts).unwrap();
    assert!(neg.is_match("a/b"));
}

#[test]
fn pathological_backtracking_performance() {
    let ten_k_a = "a".repeat(10_000);

    let pat_star = GlobPattern::compile("a*a*a*a*a*b", MatchOptions::default()).unwrap();
    let start = Instant::now();
    assert!(!pat_star.is_match(&ten_k_a));
    let elapsed_star = start.elapsed();
    assert!(
        elapsed_star.as_millis() < 50,
        "a*a*a*a*a*b vs 10k 'a's took {elapsed_star:?}, expected < 50ms"
    );

    // Also verify mixed `**` + `*` and repeated `/**/` do not suffer quadratic or exponential blowup.
    let pat_mixed = GlobPattern::compile("**a*a*a*a*a*b", MatchOptions::default()).unwrap();
    let start_mixed = Instant::now();
    assert!(!pat_mixed.is_match(&ten_k_a));
    let elapsed_mixed = start_mixed.elapsed();
    assert!(
        elapsed_mixed.as_millis() < 50,
        "**a*a*a*a*a*b vs 10k 'a's took {elapsed_mixed:?}, expected < 50ms"
    );

    let deep_slashes = "a/".repeat(5_000);
    let pat_dstar = GlobPattern::compile("a/**/a/**/a/**/a/**/b", MatchOptions::default()).unwrap();
    let start_dstar = Instant::now();
    assert!(!pat_dstar.is_match(&deep_slashes));
    let elapsed_dstar = start_dstar.elapsed();
    assert!(
        elapsed_dstar.as_millis() < 50,
        "a/**/a/**/a/**/a/**/b vs 10k chars took {elapsed_dstar:?}, expected < 50ms"
    );
}

#[test]
fn empty_text_matching() {
    assert_eq!(glob_match("*", ""), Ok(true));
    assert_eq!(glob_match("**", ""), Ok(true));
    assert_eq!(glob_match("***", ""), Ok(true));
    assert_eq!(glob_match("?", ""), Ok(false));
    assert_eq!(glob_match("a", ""), Ok(false));
    assert_eq!(glob_match("a*", ""), Ok(false));
    assert_eq!(glob_match("*a", ""), Ok(false));
    assert_eq!(glob_match("[a-z]", ""), Ok(false));
    assert_eq!(glob_match("**/", ""), Ok(false));
}

#[test]
fn every_error_variant_with_position_and_display() {
    let empty = GlobPattern::compile("", MatchOptions::default()).unwrap_err();
    assert_eq!(empty, GlobError::Empty);
    assert!(!empty.to_string().is_empty());

    let too_long = GlobPattern::compile(&"a".repeat(MAX_PATTERN_LEN + 1), MatchOptions::default())
        .unwrap_err();
    assert_eq!(too_long, GlobError::TooLong);
    assert!(!too_long.to_string().is_empty());

    let unclosed_0 = GlobPattern::compile("[abc", MatchOptions::default()).unwrap_err();
    assert_eq!(unclosed_0, GlobError::UnclosedClass { pos: 0 });
    assert!(unclosed_0.to_string().contains('0'));

    let unclosed_mid = GlobPattern::compile("foo/bar[0-9", MatchOptions::default()).unwrap_err();
    assert_eq!(unclosed_mid, GlobError::UnclosedClass { pos: 7 });

    let unclosed_neg = GlobPattern::compile("x[!", MatchOptions::default()).unwrap_err();
    assert_eq!(unclosed_neg, GlobError::UnclosedClass { pos: 1 });

    let empty_class_0 = GlobPattern::compile("[]", MatchOptions::default()).unwrap_err();
    assert_eq!(empty_class_0, GlobError::EmptyClass { pos: 0 });

    let empty_class_neg = GlobPattern::compile("ab[!]", MatchOptions::default()).unwrap_err();
    assert_eq!(empty_class_neg, GlobError::EmptyClass { pos: 2 });

    let invalid_range_0 = GlobPattern::compile("[z-a]", MatchOptions::default()).unwrap_err();
    assert_eq!(invalid_range_0, GlobError::InvalidRange { pos: 1 });

    let invalid_range_mid =
        GlobPattern::compile("ab[0-9z-a]", MatchOptions::default()).unwrap_err();
    assert_eq!(invalid_range_mid, GlobError::InvalidRange { pos: 6 });

    let dangling_outer = GlobPattern::compile(r"abc\", MatchOptions::default()).unwrap_err();
    assert_eq!(dangling_outer, GlobError::DanglingEscape);

    let dangling_in_class = GlobPattern::compile(r"[a\", MatchOptions::default()).unwrap_err();
    assert_eq!(dangling_in_class, GlobError::DanglingEscape);

    // Ensure `GlobError` implements `std::error::Error`.
    let err_obj: &dyn std::error::Error = &empty;
    assert!(!err_obj.to_string().is_empty());
}

#[test]
fn too_long_boundary_counts_unicode_chars_not_bytes() {
    // 1024 ASCII chars: allowed.
    let ok_ascii = "a".repeat(MAX_PATTERN_LEN);
    let compiled_ascii = GlobPattern::compile(&ok_ascii, MatchOptions::default()).unwrap();
    assert!(compiled_ascii.is_match(&ok_ascii));

    // 1025 ASCII chars: rejected.
    let bad_ascii = "a".repeat(MAX_PATTERN_LEN + 1);
    assert_eq!(
        GlobPattern::compile(&bad_ascii, MatchOptions::default()),
        Err(GlobError::TooLong)
    );

    // 1024 multi-byte Unicode chars (4096 bytes): allowed because limit is in chars.
    let ok_unicode = "🦀".repeat(MAX_PATTERN_LEN);
    assert_eq!(ok_unicode.len(), MAX_PATTERN_LEN * 4);
    let compiled_unicode = GlobPattern::compile(&ok_unicode, MatchOptions::default()).unwrap();
    assert!(compiled_unicode.is_match(&ok_unicode));

    // 1025 multi-byte Unicode chars: rejected.
    let bad_unicode = "🦀".repeat(MAX_PATTERN_LEN + 1);
    assert_eq!(
        GlobPattern::compile(&bad_unicode, MatchOptions::default()),
        Err(GlobError::TooLong)
    );
}

#[test]
fn compile_once_match_many_consistency_with_glob_match() {
    let patterns = [
        "render/*",
        "render/**/material",
        "agent/[a-z]*/v?",
        "a*b*c",
        r"literal/\*/\?",
        "[!0-9]*/**/*",
    ];
    let candidates = [
        "",
        "render/mesh",
        "render/material",
        "render/pbr/sub/material",
        "agent/builder/v1",
        "agent/123/v1",
        "axbyc",
        "a/b/c",
        "literal/*/?",
        "foo/bar/baz",
        "9foo/bar",
    ];

    for pattern in patterns {
        let compiled = GlobPattern::compile(pattern, MatchOptions::default()).unwrap();
        assert_eq!(compiled.as_str(), pattern);
        assert_eq!(compiled.options(), MatchOptions::default());

        for candidate in candidates {
            let via_compiled = compiled.is_match(candidate);
            let via_fn = glob_match(pattern, candidate).unwrap();
            assert_eq!(
                via_compiled, via_fn,
                "inconsistent result for pattern {pattern:?} on {candidate:?}"
            );
        }
    }
}

#[test]
fn mixed_double_star_and_single_star_backtracking() {
    // Classic trap for naive single-bookmark matchers where `*` overwrites `**`.
    assert_eq!(glob_match("a**b*c", "a/b/c/bxc"), Ok(true));
    assert_eq!(glob_match("a**b*c", "a/b/c/b/c"), Ok(false));
    assert_eq!(glob_match("a/**/b*c/**/d", "a/b/c/bxc/d"), Ok(true));
    assert_eq!(glob_match("a/**/b*c/**/d", "a/b/c/bxc/e/f/d"), Ok(true));
    assert_eq!(glob_match("a/**/b*c/**/d", "a/b/c/b/c/d"), Ok(false));
    assert_eq!(glob_match("a/**/b", "a/b/b"), Ok(true));
}

#[test]
fn custom_separator_for_dotted_capability_names() {
    let opts = MatchOptions {
        separator: Some('.'),
        case_insensitive: false,
    };

    let pat = GlobPattern::compile("render.*.shader", opts).unwrap();
    assert!(pat.is_match("render.pbr.shader"));
    assert!(!pat.is_match("render.pbr.sub.shader"));
    assert!(!pat.is_match("render.shader"));

    let deep = GlobPattern::compile("render.**.shader", opts).unwrap();
    assert!(deep.is_match("render.shader"));
    assert!(deep.is_match("render.pbr.shader"));
    assert!(deep.is_match("render.pbr.sub.shader"));
    assert!(!deep.is_match("render.xshader"));

    // `/` is now an ordinary character when separator is `.`.
    let q = GlobPattern::compile("a?b", opts).unwrap();
    assert!(q.is_match("a/b"));
    assert!(!q.is_match("a.b"));
}

#[test]
fn unicode_char_positions_in_errors() {
    // `'🦀'` is 4 bytes, 1 char. `'['` is at char index 2.
    assert_eq!(
        GlobPattern::compile("🦀a[bc", MatchOptions::default()),
        Err(GlobError::UnclosedClass { pos: 2 })
    );
    assert_eq!(
        GlobPattern::compile("🦀é[]", MatchOptions::default()),
        Err(GlobError::EmptyClass { pos: 2 })
    );
    assert_eq!(
        GlobPattern::compile("🦀[z-a]", MatchOptions::default()),
        Err(GlobError::InvalidRange { pos: 2 })
    );
}

#[test]
fn consecutive_stars_and_trailing_dir_glob() {
    assert_eq!(glob_match("a/***b", "a/x/y/b"), Ok(true));
    assert_eq!(glob_match("a/**/", "a/"), Ok(true));
    assert_eq!(glob_match("a/**/", "a/x/"), Ok(true));
    assert_eq!(glob_match("a/**/", "a/x/y/"), Ok(true));
    assert_eq!(glob_match("a/**/", "a/x"), Ok(false));
    assert_eq!(glob_match("a/**/", "a"), Ok(false));

    assert_eq!(glob_match("a/**b", "a/b"), Ok(true));
    assert_eq!(glob_match("a/**b", "a/xb"), Ok(true));
    assert_eq!(glob_match("a/**b", "a/x/yb"), Ok(true));
    assert_eq!(glob_match("a/**b", "ab"), Ok(false));

    assert_eq!(glob_match("a**/b", "a/b"), Ok(true));
    assert_eq!(glob_match("a**/b", "ax/y/b"), Ok(true));
    assert_eq!(glob_match("a**/b", "ab"), Ok(false));

    // Unmatched `]` outside a class is matched literally.
    assert_eq!(glob_match("a]b", "a]b"), Ok(true));
    assert_eq!(glob_match("a]b", "ab"), Ok(false));
}

#[test]
fn escaped_specials_inside_character_class() {
    assert_eq!(glob_match(r"[\]]", "]"), Ok(true));
    assert_eq!(glob_match(r"[\]]", "a"), Ok(false));
    assert_eq!(glob_match(r"[\\]", r"\"), Ok(true));
    assert_eq!(glob_match(r"[\!]", "!"), Ok(true));
    assert_eq!(glob_match(r"[\!]", "a"), Ok(false));
    assert_eq!(glob_match(r"[A-\]]", "Z"), Ok(true));
    assert_eq!(glob_match(r"[A-\]]", "]"), Ok(true));
    assert_eq!(glob_match(r"[A-\]]", "a"), Ok(false));
    assert_eq!(
        GlobPattern::compile(r"[a-\", MatchOptions::default()),
        Err(GlobError::DanglingEscape)
    );
}
