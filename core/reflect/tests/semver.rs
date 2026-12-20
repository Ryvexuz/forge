use reflect::semver::{
    Comparator, MAX_INPUT_LEN, Op, PreIdent, SemverErrorKind, Version, VersionReq,
};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn v(s: &str) -> Version {
    Version::parse(s).unwrap_or_else(|e| panic!("failed to parse version {s:?}: {e}"))
}

fn r(s: &str) -> VersionReq {
    VersionReq::parse(s).unwrap_or_else(|e| panic!("failed to parse req {s:?}: {e}"))
}

#[test]
fn parse_basic_versions() {
    let zero = v("0.0.0");
    assert_eq!(zero, Version::new(0, 0, 0));
    assert!(!zero.is_prerelease());

    let normal = v("1.2.3");
    assert_eq!(normal.major, 1);
    assert_eq!(normal.minor, 2);
    assert_eq!(normal.patch, 3);
    assert!(normal.pre.is_empty());
    assert!(normal.build.is_empty());

    let max = v(&format!("{}.{}.{}", u64::MAX, u64::MAX, u64::MAX));
    assert_eq!(max.major, u64::MAX);
    assert_eq!(max.minor, u64::MAX);
    assert_eq!(max.patch, u64::MAX);

    let from_str: Version = "10.20.30".parse().expect("FromStr should succeed");
    assert_eq!(from_str, Version::new(10, 20, 30));
}

#[test]
fn parse_prerelease_and_build() {
    let ver = v("1.0.0-x.7.z.92+exp.sha.5114f85");
    assert!(ver.is_prerelease());
    assert_eq!(
        ver.pre,
        vec![
            PreIdent::Alpha("x".into()),
            PreIdent::Numeric(7),
            PreIdent::Alpha("z".into()),
            PreIdent::Numeric(92),
        ]
    );
    assert_eq!(ver.build, vec!["exp", "sha", "5114f85"]);

    let hyphen = v("1.0.0-x-y-z.--+20130313144700");
    assert_eq!(
        hyphen.pre,
        vec![
            PreIdent::Alpha("x-y-z".into()),
            PreIdent::Alpha("--".into())
        ]
    );
    assert_eq!(hyphen.build, vec!["20130313144700"]);
}

#[test]
fn spec_section_11_precedence_chain() {
    let chain = [
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
    ]
    .map(v);

    for i in 0..chain.len() {
        assert_eq!(chain[i].cmp(&chain[i]), Ordering::Equal);
        for j in (i + 1)..chain.len() {
            assert_eq!(
                chain[i].cmp(&chain[j]),
                Ordering::Less,
                "expected {} < {}",
                chain[i],
                chain[j]
            );
            assert_eq!(
                chain[j].cmp(&chain[i]),
                Ordering::Greater,
                "expected {} > {}",
                chain[j],
                chain[i]
            );
        }
    }
}

#[test]
fn precedence_numeric_vs_alpha_and_prefix() {
    let ordered = [
        v("0.0.0-0"),
        v("0.0.0-1"),
        v("0.0.0-9"),
        v("0.0.0-10"),
        v(&format!("0.0.0-{}", u64::MAX)),
        v("0.0.0--"),
        v("0.0.0-0a"),
        v("0.0.0-A"),
        v("0.0.0-a"),
        v("0.0.0-a.1"),
        v("0.0.0-a.1.0"),
        v("0.0.0"),
        v("0.0.1-0"),
        v("0.1.0-0"),
        v("1.0.0-0"),
    ];

    for pair in ordered.windows(2) {
        assert!(pair[0] < pair[1], "expected {} < {}", pair[0], pair[1]);
    }
}

#[test]
fn reject_leading_zeros_core() {
    let cases = [
        ("01.2.3", 0),
        ("00.2.3", 0),
        ("1.02.3", 2),
        ("1.00.3", 2),
        ("1.2.03", 4),
        ("1.2.00", 4),
    ];
    for (input, expected_offset) in cases {
        let err = Version::parse(input).expect_err(input);
        assert_eq!(err.kind, SemverErrorKind::LeadingZero, "input: {input}");
        assert_eq!(err.offset, expected_offset, "input: {input}");
    }
}

#[test]
fn reject_leading_zeros_prerelease_numeric() {
    let cases = [
        ("1.0.0-01", 6),
        ("1.0.0-00", 6),
        ("1.0.0-alpha.01", 12),
        ("1.0.0-alpha.001.beta", 12),
    ];
    for (input, expected_offset) in cases {
        let err = Version::parse(input).expect_err(input);
        assert_eq!(err.kind, SemverErrorKind::LeadingZero, "input: {input}");
        assert_eq!(err.offset, expected_offset, "input: {input}");
    }
}

#[test]
fn allow_leading_zeros_alpha_pre_and_build() {
    for input in [
        "1.0.0-01a",
        "1.0.0-0a",
        "1.0.0-0-0",
        "1.0.0-0+001",
        "1.0.0+00.01.000",
        "1.0.0+999999999999999999999999999999999",
    ] {
        let parsed = v(input);
        assert_eq!(parsed.to_string(), input);
    }
}

#[test]
fn reject_empty_identifiers() {
    let pre_build_cases = [
        ("1.0.0-", 6),
        ("1.0.0-+", 6),
        ("1.0.0-.a", 6),
        ("1.0.0-a.", 8),
        ("1.0.0-a..b", 8),
        ("1.0.0-a.+b", 8),
        ("1.0.0+", 6),
        ("1.0.0+.a", 6),
        ("1.0.0+a.", 8),
        ("1.0.0+a..b", 8),
    ];
    for (input, expected_offset) in pre_build_cases {
        let err = Version::parse(input).expect_err(input);
        assert_eq!(err.kind, SemverErrorKind::EmptyIdentifier, "input: {input}");
        assert_eq!(err.offset, expected_offset, "input: {input}");
    }

    assert!(Version::parse("1..2").is_err());
    assert!(Version::parse(".1.2").is_err());
    assert!(Version::parse("1.2.").is_err());
}

#[test]
fn reject_u64_overflow() {
    let over = "18446744073709551616"; // u64::MAX + 1
    let cases = [
        (format!("{over}.0.0"), 0),
        (format!("0.{over}.0"), 2),
        (format!("0.0.{over}"), 4),
        (format!("1.0.0-{over}"), 6),
        (format!("1.0.0-alpha.{over}"), 12),
    ];
    for (input, expected_offset) in cases {
        let err = Version::parse(&input).expect_err(&input);
        assert_eq!(err.kind, SemverErrorKind::Overflow, "input: {input}");
        assert_eq!(err.offset, expected_offset, "input: {input}");
    }
}

#[test]
fn reject_invalid_chars_and_prefixes() {
    let cases = [
        ("v1.0.0", 0),
        (" 1.0.0", 0),
        ("1.0.0 ", 5),
        ("1.0", 3),
        ("1", 1),
        ("1.2.3.4", 5),
        ("1.0.0-a_b", 7),
        ("1.0.0-α", 6),
        ("1.0.0+a+b", 7),
        ("1.0.0+a_b", 7),
        ("1.0.0-a+b-c\n", 11),
    ];
    for (input, expected_offset) in cases {
        let err = Version::parse(input).expect_err(input);
        assert_eq!(err.offset, expected_offset, "input: {input:?}, err: {err}");
    }
}

#[test]
fn enforce_max_input_length() {
    let prefix = "1.0.0+";
    let ok_build = "a".repeat(MAX_INPUT_LEN - prefix.len());
    let ok = format!("{prefix}{ok_build}");
    assert_eq!(ok.len(), MAX_INPUT_LEN);
    assert_eq!(v(&ok).to_string(), ok);

    let too_long = format!("{ok}b");
    assert_eq!(too_long.len(), MAX_INPUT_LEN + 1);
    let err = Version::parse(&too_long).expect_err("over max len");
    assert_eq!(
        err.kind,
        SemverErrorKind::TooLong {
            len: MAX_INPUT_LEN + 1,
            max: MAX_INPUT_LEN
        }
    );
    assert_eq!(err.offset, MAX_INPUT_LEN);

    let req_ok = format!("^{ok}");
    assert_eq!(req_ok.len(), MAX_INPUT_LEN + 1);
    let req_err = VersionReq::parse(&req_ok).expect_err("req over max len");
    assert_eq!(req_err.offset, MAX_INPUT_LEN);
    assert!(matches!(req_err.kind, SemverErrorKind::TooLong { .. }));
}

#[test]
fn build_metadata_equality_ordering_and_hash() {
    let a = v("1.2.3+build.1");
    let b = v("1.2.3+build.2");
    let c = v("1.2.3");

    assert_eq!(a, b);
    assert_eq!(b, c);
    assert_eq!(a.cmp(&b), Ordering::Equal);
    assert_eq!(a.cmp_precedence(&b), Ordering::Equal);
    assert_eq!(hash_of(&a), hash_of(&b));
    assert_eq!(hash_of(&b), hash_of(&c));

    let mut set = BTreeSet::new();
    set.insert(a.clone());
    set.insert(b.clone());
    set.insert(c);
    assert_eq!(set.len(), 1);

    assert_eq!(a.to_string(), "1.2.3+build.1");
    assert_eq!(b.to_string(), "1.2.3+build.2");

    let pa = v("1.2.3-alpha.1+20130313144700");
    let pb = v("1.2.3-alpha.1+exp.sha.5114f85");
    assert_eq!(pa, pb);
    assert_eq!(pa.cmp(&pb), Ordering::Equal);
    assert_eq!(hash_of(&pa), hash_of(&pb));
    assert_eq!(pa.to_string(), "1.2.3-alpha.1+20130313144700");
    assert_eq!(pb.to_string(), "1.2.3-alpha.1+exp.sha.5114f85");
}

#[test]
fn display_round_trip_versions() {
    let samples = [
        "0.0.0",
        "0.0.1",
        "1.2.3",
        "1.2.3-0",
        "1.2.3-alpha",
        "1.2.3-alpha.1",
        "1.2.3-0.3.7",
        "1.2.3-x.7.z.92",
        "1.2.3-x-y-z.--",
        "1.2.3-01a",
        "1.2.3+001",
        "1.2.3+20130313144700",
        "1.2.3-beta+exp.sha.5114f85",
        "1.2.3+21AF26D3----117B344092BD",
        "18446744073709551615.18446744073709551615.18446744073709551615",
    ];
    for s in samples {
        let parsed = v(s);
        let printed = parsed.to_string();
        assert_eq!(printed, s);
        let reparsed = v(&printed);
        assert_eq!(reparsed, parsed);
        assert_eq!(reparsed.build, parsed.build);
    }
}

#[test]
fn display_round_trip_requirements() {
    let samples = [
        "*",
        "=1.2.3",
        "=1.2",
        "=1",
        ">1.2.3",
        ">=1.2.3",
        "<2.0.0",
        "<=1.9.9",
        "~1.2.3",
        "~1.2",
        "~1",
        "^1.2.3",
        "^0.2.3",
        "^0.0.3",
        "^0.0",
        "^0",
        "1.*",
        "1.2.*",
        ">=1.2.3, <2.0.0",
        ">=1.0.0-alpha.1, <1.0.0",
    ];
    for s in samples {
        let req = r(s);
        assert_eq!(req.to_string(), s);
        assert_eq!(r(&req.to_string()), req);
    }

    assert_eq!(r("1.2.3").to_string(), "^1.2.3");
    assert_eq!(r("1.x").to_string(), "1.*");
    assert_eq!(r("1.2.X").to_string(), "1.2.*");
    assert_eq!(r(">= 1.2.3 ,  < 2.0.0").to_string(), ">=1.2.3, <2.0.0");
    assert_eq!(r("^1.2.3+build.9").to_string(), "^1.2.3");
}

#[test]
fn req_caret_major_nonzero() {
    let req = r("^1.2.3");
    assert!(!req.matches(&v("1.2.2")));
    assert!(req.matches(&v("1.2.3")));
    assert!(req.matches(&v("1.2.4")));
    assert!(req.matches(&v("1.99.99")));
    assert!(!req.matches(&v("2.0.0")));
    assert!(!req.matches(&v("2.0.0-alpha")));

    let bare = r("1.2.3");
    assert_eq!(bare, req);

    let minor_only = r("^1.2");
    assert!(!minor_only.matches(&v("1.1.9")));
    assert!(minor_only.matches(&v("1.2.0")));
    assert!(minor_only.matches(&v("1.9.0")));
    assert!(!minor_only.matches(&v("2.0.0")));

    let major_only = r("^1");
    assert!(!major_only.matches(&v("0.9.9")));
    assert!(major_only.matches(&v("1.0.0")));
    assert!(major_only.matches(&v("1.9.9")));
    assert!(!major_only.matches(&v("2.0.0")));
}

#[test]
fn req_caret_zero_minor() {
    let req = r("^0.2.3");
    assert!(!req.matches(&v("0.2.2")));
    assert!(req.matches(&v("0.2.3")));
    assert!(req.matches(&v("0.2.9")));
    assert!(!req.matches(&v("0.3.0")));
    assert!(!req.matches(&v("1.0.0")));

    let minor_only = r("^0.2");
    assert!(!minor_only.matches(&v("0.1.9")));
    assert!(minor_only.matches(&v("0.2.0")));
    assert!(minor_only.matches(&v("0.2.9")));
    assert!(!minor_only.matches(&v("0.3.0")));

    let zero_only = r("^0");
    assert!(zero_only.matches(&v("0.0.0")));
    assert!(zero_only.matches(&v("0.9.9")));
    assert!(!zero_only.matches(&v("1.0.0")));
}

#[test]
fn req_caret_zero_patch() {
    let req = r("^0.0.3");
    assert!(!req.matches(&v("0.0.2")));
    assert!(req.matches(&v("0.0.3")));
    assert!(!req.matches(&v("0.0.3-alpha")));
    assert!(!req.matches(&v("0.0.4")));
    assert!(!req.matches(&v("0.1.0")));
    assert!(!req.matches(&v("1.0.0")));

    let zero_zero_zero = r("^0.0.0");
    assert!(zero_zero_zero.matches(&v("0.0.0")));
    assert!(!zero_zero_zero.matches(&v("0.0.1")));

    let zero_zero = r("^0.0");
    assert!(zero_zero.matches(&v("0.0.0")));
    assert!(zero_zero.matches(&v("0.0.9")));
    assert!(!zero_zero.matches(&v("0.1.0")));
}

#[test]
fn req_tilde() {
    let t3 = r("~1.2.3");
    assert!(!t3.matches(&v("1.2.2")));
    assert!(t3.matches(&v("1.2.3")));
    assert!(t3.matches(&v("1.2.9")));
    assert!(!t3.matches(&v("1.3.0")));

    let t2 = r("~1.2");
    assert!(!t2.matches(&v("1.1.9")));
    assert!(t2.matches(&v("1.2.0")));
    assert!(t2.matches(&v("1.2.9")));
    assert!(!t2.matches(&v("1.3.0")));

    let t1 = r("~1");
    assert!(!t1.matches(&v("0.9.9")));
    assert!(t1.matches(&v("1.0.0")));
    assert!(t1.matches(&v("1.9.9")));
    assert!(!t1.matches(&v("2.0.0")));

    let tz = r("~0.2.3");
    assert!(!tz.matches(&v("0.2.2")));
    assert!(tz.matches(&v("0.2.3")));
    assert!(tz.matches(&v("0.2.9")));
    assert!(!tz.matches(&v("0.3.0")));

    let tzz = r("~0.0.3");
    assert!(!tzz.matches(&v("0.0.2")));
    assert!(tzz.matches(&v("0.0.3")));
    assert!(tzz.matches(&v("0.0.9")));
    assert!(!tzz.matches(&v("0.1.0")));
}

#[test]
fn req_wildcard() {
    for star in ["*", "*.*", "*.*.*", "x", "X"] {
        let req = r(star);
        assert!(req.comparators.is_empty());
        assert!(req.matches(&v("0.0.0")));
        assert!(req.matches(&v("9.9.9")));
        assert!(!req.matches(&v("1.0.0-alpha")));
    }

    assert_eq!(VersionReq::any(), r("*"));

    for major_wild in ["1.*", "1.x", "1.X", "1.*.*"] {
        let req = r(major_wild);
        assert!(!req.matches(&v("0.9.9")));
        assert!(req.matches(&v("1.0.0")));
        assert!(req.matches(&v("1.9.9")));
        assert!(!req.matches(&v("2.0.0")));
        assert!(!req.matches(&v("1.0.0-alpha")));
    }

    for minor_wild in ["1.2.*", "1.2.x", "1.2.X"] {
        let req = r(minor_wild);
        assert!(!req.matches(&v("1.1.9")));
        assert!(req.matches(&v("1.2.0")));
        assert!(req.matches(&v("1.2.9")));
        assert!(!req.matches(&v("1.3.0")));
        assert!(!req.matches(&v("1.2.0-rc.1")));
    }
}

#[test]
fn req_exact_and_ordering_ops() {
    let eq = r("=1.2.3");
    assert!(eq.matches(&v("1.2.3")));
    assert!(eq.matches(&v("1.2.3+build.5")));
    assert!(!eq.matches(&v("1.2.4")));
    assert!(!eq.matches(&v("1.2.3-alpha")));

    let eq_minor = r("=1.2");
    assert!(!eq_minor.matches(&v("1.1.9")));
    assert!(eq_minor.matches(&v("1.2.0")));
    assert!(eq_minor.matches(&v("1.2.9")));
    assert!(!eq_minor.matches(&v("1.3.0")));

    let gt = r(">1.2");
    assert!(!gt.matches(&v("1.2.9")));
    assert!(gt.matches(&v("1.3.0")));

    let gt_major = r(">1");
    assert!(!gt_major.matches(&v("1.9.9")));
    assert!(gt_major.matches(&v("2.0.0")));

    let ge = r(">=1.2.3");
    assert!(!ge.matches(&v("1.2.2")));
    assert!(ge.matches(&v("1.2.3")));
    assert!(ge.matches(&v("2.0.0")));

    let lt = r("<1.2");
    assert!(lt.matches(&v("1.1.9")));
    assert!(!lt.matches(&v("1.2.0")));

    let le = r("<=1.2");
    assert!(le.matches(&v("1.2.9")));
    assert!(!le.matches(&v("1.3.0")));

    let le_major = r("<=1");
    assert!(le_major.matches(&v("1.9.9")));
    assert!(!le_major.matches(&v("2.0.0")));
}

#[test]
fn req_compound_ranges() {
    let range = r(">=1.2.3, <2.0.0");
    assert!(!range.matches(&v("1.2.2")));
    assert!(range.matches(&v("1.2.3")));
    assert!(range.matches(&v("1.9.9")));
    assert!(!range.matches(&v("2.0.0")));
    assert!(!range.matches(&v("1.5.0-alpha")));

    let spaced = VersionReq::parse("  >= 1.0.0 , <= 1.2.0 , != 1.1.0");
    assert!(spaced.is_err());

    let multi = r(">= 1.0.0, <= 1.5.0, > 1.1.0");
    assert!(!multi.matches(&v("1.1.0")));
    assert!(multi.matches(&v("1.1.1")));
    assert!(multi.matches(&v("1.5.0")));
    assert!(!multi.matches(&v("1.5.1")));

    let empty_intersection = r(">=2.0.0, <1.0.0");
    assert!(!empty_intersection.matches(&v("1.5.0")));
    assert!(!empty_intersection.matches(&v("2.0.0")));
}

#[test]
fn req_prerelease_matching_rule() {
    let caret_pre = r("^1.2.3-beta.2");
    assert!(!caret_pre.matches(&v("1.2.3-beta.1")));
    assert!(caret_pre.matches(&v("1.2.3-beta.2")));
    assert!(caret_pre.matches(&v("1.2.3-beta.11")));
    assert!(caret_pre.matches(&v("1.2.3-rc.1")));
    assert!(caret_pre.matches(&v("1.2.3")));
    assert!(caret_pre.matches(&v("1.2.4")));
    assert!(!caret_pre.matches(&v("1.2.4-alpha.1")));
    assert!(!caret_pre.matches(&v("2.0.0")));

    let range_pre = r(">=1.0.0-alpha, <2.0.0");
    assert!(!range_pre.matches(&v("1.0.0-0")));
    assert!(range_pre.matches(&v("1.0.0-alpha")));
    assert!(range_pre.matches(&v("1.0.0-beta.1")));
    assert!(range_pre.matches(&v("1.0.0")));
    assert!(range_pre.matches(&v("1.5.0")));
    assert!(!range_pre.matches(&v("1.1.0-alpha")));
    assert!(!range_pre.matches(&v("2.0.0-alpha")));

    let exact_pre = r("=1.0.0-rc.1");
    assert!(exact_pre.matches(&v("1.0.0-rc.1")));
    assert!(exact_pre.matches(&v("1.0.0-rc.1+build.99")));
    assert!(!exact_pre.matches(&v("1.0.0-rc.2")));
    assert!(!exact_pre.matches(&v("1.0.0")));

    let tilde_pre = r("~1.2.3-rc.1");
    assert!(tilde_pre.matches(&v("1.2.3-rc.2")));
    assert!(tilde_pre.matches(&v("1.2.3")));
    assert!(tilde_pre.matches(&v("1.2.9")));
    assert!(!tilde_pre.matches(&v("1.2.4-alpha")));
    assert!(!tilde_pre.matches(&v("1.3.0")));

    let zero_patch_pre = r("^0.0.3-alpha");
    assert!(zero_patch_pre.matches(&v("0.0.3-beta")));
    assert!(zero_patch_pre.matches(&v("0.0.3")));
    assert!(!zero_patch_pre.matches(&v("0.0.4")));

    // Direct Comparator::matches enforces the same rule.
    let single = Comparator {
        op: Op::Ge,
        major: 1,
        minor: Some(0),
        patch: Some(0),
        pre: vec![],
    };
    assert!(single.matches(&v("1.0.0")));
    assert!(!single.matches(&v("1.0.1-alpha")));
}

#[test]
fn req_reject_invalid_requirements() {
    let invalid = [
        "",
        "   ",
        ">=1.0.0,",
        ",>=1.0.0",
        ">=1.0.0, , <2.0.0",
        "*, >=1.0.0",
        ">=1.0.0, *",
        "*, *",
        ">=1.*",
        "^1.*",
        "~1.2.*",
        "=1.*",
        "<1.2.*",
        "^1.2-alpha",
        "^1-alpha",
        "1.*-alpha",
        "*.1",
        "1.*.2",
        "==1.0.0",
        "~=1.0.0",
        "!=1.0.0",
        ">==1.0.0",
        "01.2.3",
        "1.2.3-01",
        "1.2.3+bad_meta",
        "1.2+build",
        "18446744073709551616.0.0",
        ">=",
        "^",
        "~",
    ];
    for input in invalid {
        let err = VersionReq::parse(input).expect_err(&format!("expected error for {input:?}"));
        assert!(
            err.offset <= input.len(),
            "offset out of range for {input:?}"
        );
    }
}

#[test]
fn garbage_input_fuzz_no_panics() {
    let long_digits = "9".repeat(300);
    let long_alpha = "a".repeat(257);
    let long_dots = ".".repeat(256);
    let long_utf8 = "🦀".repeat(70);
    let corpus: Vec<&str> = vec![
        "",
        " ",
        "\t\r\n",
        "\0",
        "a",
        ".",
        "..",
        "...",
        "-",
        "+",
        "-+",
        "+-",
        "0",
        "0.0",
        "0.0.",
        "0.0.0.",
        "0.0.0-",
        "0.0.0+",
        "0.0.0-.",
        "0.0.0+.",
        "0.0.0-..",
        "0.0.0+..",
        "1.2.3-a+b+c",
        "1.2.3--",
        "1.2.3----.----",
        "1.2.3-0.0.0",
        "1.2.3-00.0",
        "99999999999999999999999999.0.0",
        "v1.2.3",
        "V1.2.3",
        "===",
        ">>>",
        "<<<",
        "^^^",
        "~~~",
        "***",
        "*.*.*.*",
        "x.x.x.x",
        "1.x.2",
        ">=,<=,=",
        "1.0.0 || 2.0.0",
        "1.0.0 - 2.0.0",
        "1.2.3\u{00A0}",
        "١.٢.٣",
        "🚀.🔥.✨",
        "1.0.0-🦀",
        "1.0.0+🦀",
        "\u{FEFF}1.0.0",
        &long_digits,
        &long_alpha,
        &long_dots,
        &long_utf8,
    ];

    for sample in corpus {
        match Version::parse(sample) {
            Ok(parsed) => {
                assert_eq!(parsed.to_string(), sample);
            }
            Err(err) => {
                assert!(err.offset <= sample.len());
                let _ = err.to_string();
            }
        }
        match VersionReq::parse(sample) {
            Ok(req) => {
                let printed = req.to_string();
                let reparsed = r(&printed);
                assert_eq!(reparsed, req);
                let _ = req.matches(&v("1.0.0"));
                let _ = req.matches(&v("1.0.0-alpha"));
            }
            Err(err) => {
                assert!(err.offset <= sample.len());
                let _ = err.to_string();
            }
        }
    }
}

#[test]
fn ord_and_eq_contract_consistency() {
    let versions = [
        "0.0.0",
        "0.0.0+a",
        "0.0.1-alpha",
        "0.0.1-alpha+1",
        "0.0.1-alpha.1",
        "0.0.1-beta",
        "0.0.1",
        "0.0.1+z",
        "1.0.0-0",
        "1.0.0-a",
        "1.0.0",
        "2.0.0",
    ]
    .map(v);

    for a in &versions {
        assert_eq!(a, a);
        assert_eq!(a.cmp(a), Ordering::Equal);
        for b in &versions {
            assert_eq!(a.cmp(b) == Ordering::Equal, a == b);
            assert_eq!(a.cmp(b), b.cmp(a).reverse());
            assert_eq!(a.partial_cmp(b), Some(a.cmp(b)));
            if a == b {
                assert_eq!(hash_of(a), hash_of(b));
            }
            for c in &versions {
                if a.cmp(b) != Ordering::Greater && b.cmp(c) != Ordering::Greater {
                    assert_ne!(a.cmp(c), Ordering::Greater);
                }
            }
        }
    }
}

#[test]
fn determinism_across_repeated_runs() {
    let raw = [
        "2.0.0",
        "1.0.0-rc.1",
        "1.0.0-alpha.beta",
        "1.0.0+build.2",
        "1.0.0-beta.11",
        "1.0.0-alpha",
        "1.0.0-beta.2",
        "1.0.0-alpha.1",
        "1.0.0-beta",
        "0.0.1",
    ];

    let mut first: Vec<Version> = raw.iter().map(|s| v(s)).collect();
    first.sort();
    let expected: Vec<String> = first.iter().map(ToString::to_string).collect();

    let mut reversed: Vec<Version> = raw.iter().rev().map(|s| v(s)).collect();
    reversed.sort();
    let actual: Vec<String> = reversed.iter().map(ToString::to_string).collect();
    assert_eq!(actual, expected);

    let req = r(">=1.0.0-alpha, <2.0.0");
    let matched_a: Vec<String> = first
        .iter()
        .filter(|ver| req.matches(ver))
        .map(ToString::to_string)
        .collect();
    let matched_b: Vec<String> = reversed
        .iter()
        .filter(|ver| req.matches(ver))
        .map(ToString::to_string)
        .collect();
    assert_eq!(matched_a, matched_b);
    assert_eq!(matched_a.len(), 8);
}
