use std::collections::BTreeSet;

use agent_api::json_pointer::{
    ArrayIndex, JsonPointer, MAX_POINTER_BYTES, MAX_POINTER_DEPTH, PointerError, array_index,
    escape_token, unescape_token,
};

fn toks(p: &str) -> Vec<String> {
    JsonPointer::parse(p)
        .unwrap_or_else(|e| panic!("{p:?} should parse: {e}"))
        .tokens()
        .to_vec()
}

fn ptr(p: &str) -> JsonPointer {
    JsonPointer::parse(p).unwrap_or_else(|e| panic!("{p:?} should parse: {e}"))
}

#[test]
fn rfc6901_section5_examples_decode_to_expected_tokens() {
    let cases: [(&str, &[&str]); 12] = [
        ("", &[]),
        ("/foo", &["foo"]),
        ("/foo/0", &["foo", "0"]),
        ("/", &[""]),
        ("/a~1b", &["a/b"]),
        ("/c%d", &["c%d"]),
        ("/e^f", &["e^f"]),
        ("/g|h", &["g|h"]),
        ("/i\\j", &["i\\j"]),
        ("/k\"l", &["k\"l"]),
        ("/ ", &[" "]),
        ("/m~0n", &["m~n"]),
    ];
    for (input, expected) in cases {
        let got = toks(input);
        assert_eq!(got, expected, "tokens of {input:?}");
        assert_eq!(ptr(input).to_string(), input, "display of {input:?}");
    }
}

#[test]
fn empty_string_is_root_with_no_tokens() {
    let p = ptr("");
    assert!(p.tokens().is_empty());
    assert_eq!(p, JsonPointer::root());
    assert_eq!(p.to_string(), "");
    assert_eq!(JsonPointer::default(), JsonPointer::root());
}

#[test]
fn slashes_produce_empty_tokens() {
    assert_eq!(toks("/"), vec![String::new()]);
    assert_eq!(toks("//"), vec![String::new(), String::new()]);
    assert_eq!(toks("/a/"), vec!["a".to_owned(), String::new()]);
    assert_eq!(toks("//b"), vec![String::new(), "b".to_owned()]);
    assert_ne!(ptr("/"), JsonPointer::root());
}

#[test]
fn tilde_zero_one_decodes_to_literal_tilde_one_not_slash() {
    assert_eq!(toks("/~01"), vec!["~1".to_owned()]);
    assert_eq!(toks("/~1"), vec!["/".to_owned()]);
    assert_eq!(toks("/~10"), vec!["/0".to_owned()]);
    assert_eq!(toks("/~00"), vec!["~0".to_owned()]);
    assert_ne!(ptr("/~01"), ptr("/~1"));
    assert_eq!(unescape_token("~01"), Ok("~1".to_owned()));
    // Escaping must re-encode the tilde first so the round trip is exact.
    assert_eq!(escape_token("~1"), "~01");
    assert_eq!(ptr("/~01").to_string(), "/~01");
}

#[test]
fn lone_trailing_tilde_is_bad_escape() {
    assert_eq!(
        JsonPointer::parse("/~"),
        Err(PointerError::BadEscape { offset: 1 })
    );
    assert_eq!(
        JsonPointer::parse("/abc~"),
        Err(PointerError::BadEscape { offset: 4 })
    );
    assert_eq!(
        unescape_token("x~"),
        Err(PointerError::BadEscape { offset: 1 })
    );
}

#[test]
fn tilde_followed_by_other_chars_is_rejected_with_offset() {
    assert_eq!(
        JsonPointer::parse("/~2"),
        Err(PointerError::BadEscape { offset: 1 })
    );
    assert_eq!(
        JsonPointer::parse("/ok/x~a"),
        Err(PointerError::BadEscape { offset: 5 })
    );
    assert_eq!(
        JsonPointer::parse("/~/x"),
        Err(PointerError::BadEscape { offset: 1 })
    );
    assert_eq!(
        unescape_token("~0~2"),
        Err(PointerError::BadEscape { offset: 2 })
    );
    // A multibyte char after '~' must not cause a slicing panic.
    assert_eq!(
        unescape_token("~é"),
        Err(PointerError::BadEscape { offset: 0 })
    );
}

#[test]
fn missing_leading_slash_is_rejected() {
    for input in ["foo", "foo/bar", "~0", " /a", "#/a", "0"] {
        assert_eq!(
            JsonPointer::parse(input),
            Err(PointerError::MissingLeadingSlash),
            "{input:?}"
        );
    }
}

#[test]
fn from_str_matches_parse() {
    let p: JsonPointer = "/a~1b/~0".parse().expect("valid pointer");
    assert_eq!(p, ptr("/a~1b/~0"));
    assert_eq!(
        "nope".parse::<JsonPointer>(),
        Err(PointerError::MissingLeadingSlash)
    );
}

#[test]
fn display_round_trips_fifty_valid_pointers() {
    let inputs: [&str; 50] = [
        "",
        "/",
        "//",
        "///",
        "/foo",
        "/foo/0",
        "/foo/bar/baz",
        "/a~1b",
        "/m~0n",
        "/~0",
        "/~1",
        "/~01",
        "/~10",
        "/~00",
        "/~11",
        "/~0~1~0~1",
        "/c%d",
        "/e^f",
        "/g|h",
        "/i\\j",
        "/k\"l",
        "/ ",
        "/  /  ",
        "/a/",
        "//a",
        "/a//b",
        "/-",
        "/0",
        "/01",
        "/items/-",
        "/items/7",
        "/1e2",
        "/+1",
        "/-1",
        "/x y",
        "/tab\there",
        "/new\nline",
        "/nul\u{0}byte",
        "/ünïcödé",
        "/日本語/キー",
        "/emoji🦀/🚀",
        "/\u{1F600}~1\u{1F601}",
        "/RTL\u{202E}",
        "/a~1b~1c/d~0e~0f",
        "/%2F",
        "/#",
        "/?query=1&b=2",
        "/{\"json\":true}",
        "/[0]",
        "/deep/er/and/deeper/still/0/-/~0~1",
    ];
    let unique: BTreeSet<&str> = inputs.iter().copied().collect();
    assert_eq!(unique.len(), 50, "inputs must be distinct");
    for input in inputs {
        let p = ptr(input);
        assert_eq!(p.to_string(), input, "round trip of {input:?}");
        assert_eq!(ptr(&p.to_string()), p, "reparse of {input:?}");
    }
}

#[test]
fn escape_and_unescape_are_inverses() {
    let tokens = [
        "",
        "/",
        "~",
        "//",
        "~~",
        "~/",
        "/~",
        "a/b",
        "m~n",
        "~0",
        "~1",
        "~01",
        "a~1/b~0/c",
        "日本/~語",
    ];
    for t in tokens {
        let escaped = escape_token(t);
        assert!(!escaped.contains('/'), "escaped {t:?} has raw slash");
        assert_eq!(unescape_token(&escaped), Ok(t.to_owned()), "{t:?}");
    }
    assert_eq!(escape_token("a/b~c"), "a~1b~0c");
    assert_eq!(escape_token("~/"), "~0~1");
}

#[test]
fn push_builds_pointer_with_escaped_display() {
    let mut p = JsonPointer::root();
    p.push("foo");
    p.push("a/b");
    p.push("m~n");
    p.push("");
    assert_eq!(p.tokens(), ["foo", "a/b", "m~n", ""]);
    assert_eq!(p.to_string(), "/foo/a~1b/m~0n/");
    assert_eq!(ptr(&p.to_string()), p);
}

#[test]
fn parent_walks_up_to_root() {
    let p = ptr("/a/b~1c/0");
    let p1 = p.parent().expect("has parent");
    assert_eq!(p1, ptr("/a/b~1c"));
    let p2 = p1.parent().expect("has parent");
    assert_eq!(p2, ptr("/a"));
    let p3 = p2.parent().expect("has parent");
    assert_eq!(p3, JsonPointer::root());
    assert_eq!(p3.parent(), None);
    assert_eq!(ptr("/").parent(), Some(JsonPointer::root()));
}

#[test]
fn is_prefix_of_is_token_wise_and_reflexive() {
    let root = JsonPointer::root();
    let a = ptr("/a");
    let ab = ptr("/a/b");
    assert!(root.is_prefix_of(&root));
    assert!(root.is_prefix_of(&ab));
    assert!(a.is_prefix_of(&a));
    assert!(a.is_prefix_of(&ab));
    assert!(ab.is_prefix_of(&ab));
    assert!(!ab.is_prefix_of(&a));
    assert!(!a.is_prefix_of(&root));
    // String-prefix but not token-prefix.
    assert!(!a.is_prefix_of(&ptr("/ab")));
    // Escapes compare by decoded value.
    assert!(ptr("/a~1b").is_prefix_of(&ptr("/a~1b/c")));
    assert!(!ptr("/a").is_prefix_of(&ptr("/a~1b")));
    // Empty token is not the same as no token.
    assert!(!ptr("/").is_prefix_of(&a));
    assert!(ptr("/").is_prefix_of(&ptr("//x")));
}

#[test]
fn array_index_accepts_zero_seven_and_dash() {
    assert_eq!(array_index("0", 1), Ok(ArrayIndex::At(0)));
    assert_eq!(array_index("7", 8), Ok(ArrayIndex::At(7)));
    assert_eq!(array_index("10", 11), Ok(ArrayIndex::At(10)));
    assert_eq!(array_index("-", 0), Ok(ArrayIndex::End));
    assert_eq!(array_index("-", 5), Ok(ArrayIndex::End));
}

#[test]
fn array_index_rejects_malformed_tokens() {
    for bad in [
        "01", "00", "+1", "1e2", "-1", " 1", "1 ", "1 2", "", "0x1", "1.0", "--", "١",
    ] {
        assert_eq!(
            array_index(bad, usize::MAX),
            Err(PointerError::BadIndex(bad.to_owned())),
            "{bad:?}"
        );
    }
}

#[test]
fn array_index_out_of_range_reports_index_and_len() {
    assert_eq!(
        array_index("0", 0),
        Err(PointerError::IndexOutOfRange { index: 0, len: 0 })
    );
    assert_eq!(
        array_index("8", 8),
        Err(PointerError::IndexOutOfRange { index: 8, len: 8 })
    );
    assert_eq!(
        array_index("123", 5),
        Err(PointerError::IndexOutOfRange { index: 123, len: 5 })
    );
}

#[test]
fn array_index_overflowing_usize_is_bad_index() {
    let max = usize::MAX.to_string();
    assert_eq!(
        array_index(&max, usize::MAX),
        Err(PointerError::IndexOutOfRange {
            index: usize::MAX,
            len: usize::MAX
        })
    );
    let overflow = format!("{max}0");
    assert_eq!(
        array_index(&overflow, usize::MAX),
        Err(PointerError::BadIndex(overflow.clone()))
    );
    let huge = "9".repeat(100);
    assert_eq!(
        array_index(&huge, usize::MAX),
        Err(PointerError::BadIndex(huge.clone()))
    );
}

#[test]
fn depth_cap_is_enforced() {
    let at_cap = "/a".repeat(MAX_POINTER_DEPTH);
    assert_eq!(ptr(&at_cap).tokens().len(), MAX_POINTER_DEPTH);
    let over = "/a".repeat(MAX_POINTER_DEPTH + 1);
    assert_eq!(
        JsonPointer::parse(&over),
        Err(PointerError::TooLong {
            max: MAX_POINTER_DEPTH
        })
    );
    let empties = "/".repeat(MAX_POINTER_DEPTH + 1);
    assert_eq!(
        JsonPointer::parse(&empties),
        Err(PointerError::TooLong {
            max: MAX_POINTER_DEPTH
        })
    );
}

#[test]
fn length_cap_is_enforced_in_bytes() {
    let at_cap = format!("/{}", "x".repeat(MAX_POINTER_BYTES - 1));
    assert_eq!(at_cap.len(), MAX_POINTER_BYTES);
    assert_eq!(ptr(&at_cap).tokens()[0].len(), MAX_POINTER_BYTES - 1);
    let over = format!("/{}", "x".repeat(MAX_POINTER_BYTES));
    assert_eq!(
        JsonPointer::parse(&over),
        Err(PointerError::TooLong {
            max: MAX_POINTER_BYTES
        })
    );
    // Multibyte: 2048 two-byte chars plus the slash exceed the byte cap.
    let multibyte = format!("/{}", "é".repeat(2048));
    assert_eq!(
        JsonPointer::parse(&multibyte),
        Err(PointerError::TooLong {
            max: MAX_POINTER_BYTES
        })
    );
    // Over-long input without a leading slash still reports the cap first.
    assert_eq!(
        JsonPointer::parse(&"x".repeat(MAX_POINTER_BYTES + 1)),
        Err(PointerError::TooLong {
            max: MAX_POINTER_BYTES
        })
    );
}

#[test]
fn unicode_tokens_parse_and_report_byte_offsets() {
    assert_eq!(
        toks("/日本語/ünï~1cödé/🦀"),
        vec!["日本語".to_owned(), "ünï/cödé".to_owned(), "🦀".to_owned()]
    );
    // "/日" is 4 bytes, so the '~' sits at byte offset 4.
    assert_eq!(
        JsonPointer::parse("/日~x"),
        Err(PointerError::BadEscape { offset: 4 })
    );
    assert_eq!(escape_token("ключ/значение"), "ключ~1значение");
}

#[test]
fn derived_ordering_is_by_decoded_token_sequence() {
    let mut list = vec![
        ptr("/b"),
        ptr("/a/b"),
        ptr(""),
        ptr("/a"),
        ptr("/"),
        ptr("/~01"),
        ptr("/~1"),
        ptr("/a/a"),
    ];
    list.sort();
    let rendered: Vec<String> = list.iter().map(ToString::to_string).collect();
    // Tokens: [], [""], ["/"], ["a"], ["a","a"], ["a","b"], ["b"], ["~1"].
    assert_eq!(
        rendered,
        ["", "/", "/~1", "/a", "/a/a", "/a/b", "/b", "/~01"]
    );
    // Sorting is stable across repeated runs and through a BTreeSet.
    let set: BTreeSet<JsonPointer> = list.iter().rev().cloned().collect();
    assert_eq!(set.into_iter().collect::<Vec<_>>(), list);
    assert!(ptr("/a") < ptr("/a/b"));
    assert!(ptr("/~1") < ptr("/~01"));
}

#[test]
fn errors_have_readable_messages() {
    assert!(
        PointerError::BadEscape { offset: 3 }
            .to_string()
            .contains('3')
    );
    assert!(
        PointerError::IndexOutOfRange { index: 9, len: 2 }
            .to_string()
            .contains("9")
    );
    let err: Box<dyn std::error::Error> = Box::new(PointerError::MissingLeadingSlash);
    assert!(!err.to_string().is_empty());
}

#[test]
fn arbitrary_inputs_never_panic() {
    let samples = [
        "~",
        "/~",
        "~~",
        "/~~",
        "/~0~",
        "/\u{FFFD}~",
        "/\0",
        "/~\u{10FFFF}",
        "//~1~",
        "/é~",
    ];
    for s in samples {
        let _ = JsonPointer::parse(s);
        let _ = unescape_token(s);
        let _ = array_index(s, 3);
        let _ = escape_token(s);
    }
}
