//! Accept/reject behaviour of the strict flat TOML parser, including reported line numbers.

use foundation::flat_toml::{
    DEFAULT_MAX_BYTES, FlatToml, FlatTomlErrorKind as Kind, FlatTomlOptions,
    FlatTomlValue as Value, SectionPolicy, parse,
};

fn ok(text: &str) -> FlatToml {
    parse(text, &FlatTomlOptions::default()).unwrap_or_else(|e| panic!("{text:?}: {e}"))
}

#[track_caller]
fn assert_err_with(options: &FlatTomlOptions<'_>, text: &str, line: usize, kind: Kind) {
    match parse(text, options) {
        Ok(doc) => panic!("{text:?} was accepted: {doc:?}"),
        Err(e) => assert_eq!((e.line, e.kind), (line, kind), "{text:?}"),
    }
}

#[track_caller]
fn assert_err(text: &str, line: usize, kind: Kind) {
    assert_err_with(&FlatTomlOptions::default(), text, line, kind);
}

/// Parse `text` as the value of a single key.
fn value(text: &str) -> Value {
    ok(&format!("k = {text}\n")).root.get("k").unwrap().clone()
}

#[track_caller]
fn assert_value_err(text: &str, kind: Kind) {
    assert_err(&format!("# first line\nk = {text}\n"), 2, kind);
}

fn s(text: &str) -> String {
    text.to_string()
}

// --- accepted input ---

#[test]
fn parses_crate_style_config() {
    let doc = ok(r#"# Limits for the example crate.
max_config_bytes = 65536
length_tol_mm = "1e-5"   # quoted decimal
	canonical_unit	=	"mm"

[limits] # trailing comment
max_path_length = 256
scale = 0.5
enabled = true

[crate]
name = "live-link"
"#);
    assert_eq!(
        doc.root.get("max_config_bytes").unwrap().as_i64(),
        Some(65536)
    );
    assert_eq!(
        doc.root.get("length_tol_mm").unwrap().as_str(),
        Some("1e-5")
    );
    assert_eq!(doc.root.get("canonical_unit").unwrap().as_str(), Some("mm"));
    assert_eq!(doc.root.entries["canonical_unit"].line, 4);
    assert_eq!(doc.sections["limits"].line, 6);
    assert_eq!(
        doc.get("limits", "max_path_length").unwrap().as_i64(),
        Some(256)
    );
    assert_eq!(doc.get("limits", "scale").unwrap().as_f64(), Some(0.5));
    assert_eq!(doc.get("limits", "enabled").unwrap().as_bool(), Some(true));
    assert_eq!(
        doc.get("crate", "name").unwrap().as_str(),
        Some("live-link")
    );
    assert_eq!(doc.get("crate", "missing"), None);
    assert_eq!(doc.get("missing", "name"), None);
    assert_eq!(doc.root.get("name"), None);
}

#[test]
fn empty_documents_and_sections_are_valid() {
    for text in ["", "\n\n", "  \t", "# only a comment", "\r\n# c\r\n"] {
        let doc = ok(text);
        assert!(
            doc.root.entries.is_empty() && doc.sections.is_empty(),
            "{text:?}"
        );
    }
    let doc = ok("[ a ]\n[b]");
    assert_eq!(doc.sections.len(), 2);
    assert!(doc.sections["a"].entries.is_empty());
}

#[test]
fn same_key_in_different_sections_is_not_a_duplicate() {
    let doc = ok("k = 1\n[a]\nk = 2\n[b]\nk = 3");
    assert_eq!(doc.root.get("k"), Some(&Value::Int(1)));
    assert_eq!(doc.get("a", "k"), Some(&Value::Int(2)));
    assert_eq!(doc.get("b", "k"), Some(&Value::Int(3)));
}

#[test]
fn crlf_matches_lf() {
    let lf = "a = 1 # c\n\n[s]\nb = [\n  \"x\", # c\n  \"y\",\n]\nc = \"z\"\n";
    assert_eq!(ok(lf), ok(&lf.replace('\n', "\r\n")));
}

#[test]
fn parses_strings_and_escapes() {
    assert_eq!(value(r#""""#), Value::String(s("")));
    assert_eq!(value(r#""a # b = [c]""#), Value::String(s("a # b = [c]")));
    assert_eq!(value(r#""é 日本""#), Value::String(s("é 日本")));
    assert_eq!(
        value(r#""\b\t\n\f\r\"\\ \u00e9 \U0001F600""#),
        Value::String(s("\u{8}\t\n\u{c}\r\"\\ é 😀"))
    );
    // An escaped backslash does not escape the closing quote.
    assert_eq!(value(r#""dir\\" # c"#), Value::String(s("dir\\")));
}

#[test]
fn parses_integers() {
    for (text, expected) in [
        ("0", 0),
        ("-0", 0),
        ("+7", 7),
        ("-17", -17),
        ("1_000_000", 1_000_000),
        ("0xDEAD_beef", 0xDEAD_BEEF),
        ("9223372036854775807", i64::MAX),
        ("-9223372036854775808", i64::MIN),
        ("0x7fffffffffffffff", i64::MAX),
    ] {
        assert_eq!(value(text), Value::Int(expected), "{text}");
    }
}

#[test]
fn parses_floats() {
    for (text, expected) in [
        ("0.5", 0.5),
        ("-0.25", -0.25),
        ("+1.0", 1.0),
        ("1e-5", 1e-5),
        ("6.02E+23", 6.02e23),
        ("1e06", 1e6),
        ("1_000.2_5", 1000.25),
        ("0.0", 0.0),
        ("0e5", 0.0),
    ] {
        assert_eq!(value(text), Value::Float(expected), "{text}");
    }
}

#[test]
fn parses_arrays() {
    assert_eq!(value("[]"), Value::Array(vec![]));
    assert_eq!(
        value("[1,2 , 3]"),
        Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)])
    );
    assert_eq!(
        value("[\n  \"a,]#\", # comment\n\n  \"b\"\n  , true, 1.5,\n] # end"),
        Value::Array(vec![
            Value::String(s("a,]#")),
            Value::String(s("b")),
            Value::Bool(true),
            Value::Float(1.5),
        ])
    );
}

#[test]
fn lines_are_counted_through_multiline_arrays() {
    let doc = ok("a = [\n  1,\n  2,\n]\nb = 3");
    assert_eq!(doc.root.entries["a"].line, 1);
    assert_eq!(doc.root.entries["b"].line, 5);
    assert_err(
        "a = [\n  1,\n]\n\na = 2",
        5,
        Kind::DuplicateKey {
            key: s("a"),
            first_line: 1,
        },
    );
}

#[test]
fn accessors_do_not_convert_between_types() {
    let values = [
        Value::String(s("1")),
        Value::Int(1),
        Value::Float(1.0),
        Value::Bool(true),
        Value::Array(vec![Value::Int(1)]),
    ];
    for (i, v) in values.iter().enumerate() {
        let matches = [
            v.as_str().is_some(),
            v.as_i64().is_some(),
            v.as_f64().is_some(),
            v.as_bool().is_some(),
            v.as_array().is_some(),
        ];
        for (j, matched) in matches.into_iter().enumerate() {
            assert_eq!(matched, i == j, "{v:?} accessor {j}");
        }
    }
}

// --- options ---

#[test]
fn bare_strings_are_opt_in() {
    assert_err("mode = fast", 1, Kind::InvalidValue(s("fast")));

    let options = FlatTomlOptions {
        allow_bare_strings: true,
        ..Default::default()
    };
    let doc = parse(
        "mode = fast # c\npath = tests/fix-1.bin\nlist = [a, _b]\non = true",
        &options,
    )
    .unwrap();
    assert_eq!(doc.root.get("mode").unwrap().as_str(), Some("fast"));
    assert_eq!(
        doc.root.get("path").unwrap().as_str(),
        Some("tests/fix-1.bin")
    );
    assert_eq!(
        doc.root.get("list").unwrap().as_array(),
        Some(&[Value::String(s("a")), Value::String(s("_b"))][..])
    );
    assert_eq!(doc.root.get("on").unwrap().as_bool(), Some(true));

    assert_err_with(
        &options,
        "k = two words",
        1,
        Kind::TrailingContent(s("words")),
    );
    assert_err_with(&options, "k = True", 1, Kind::InvalidValue(s("True")));
    assert_err_with(&options, "k = NaN", 1, Kind::NonFiniteNumber(s("NaN")));
    assert_err_with(&options, "k = 1st", 1, Kind::InvalidNumber(s("1st")));
    assert_err_with(&options, "k = a\"b\"", 1, Kind::InvalidValue(s("a\"b\"")));
    assert_err_with(&options, "k = a=b", 1, Kind::InvalidValue(s("a=b")));
}

#[test]
fn unknown_sections_are_rejected() {
    let only = |names| FlatTomlOptions {
        sections: SectionPolicy::Only(names),
        ..Default::default()
    };
    assert!(parse("a = 1\n[limits]\nb = 2", &only(&["limits", "crate"])).is_ok());
    assert_err_with(
        &only(&["limits"]),
        "[limits]\nb = 2\n[limit]\nb = 3",
        3,
        Kind::UnknownSection(s("limit")),
    );
    assert!(parse("a = 1", &only(&[])).is_ok());
    assert_err_with(
        &only(&[]),
        "a = 1\n[limits]",
        2,
        Kind::UnknownSection(s("limits")),
    );
}

#[test]
fn unknown_keys_report_the_first_in_document_order() {
    let doc = ok("known = 1\nzeta = 2\nalpha = 3");
    assert_eq!(
        doc.root.reject_unknown_keys(&["known", "zeta", "alpha"]),
        Ok(())
    );
    let err = doc.root.reject_unknown_keys(&["known"]).unwrap_err();
    assert_eq!((err.line, err.kind), (2, Kind::UnknownKey(s("zeta"))));
}

#[test]
fn size_limit_is_inclusive_and_counts_bytes() {
    let text = "a = 1\nb = 2\n";
    let limit = |max_bytes| FlatTomlOptions {
        max_bytes,
        ..Default::default()
    };
    assert!(parse(text, &limit(12)).is_ok());
    assert_err_with(&limit(11), text, 2, Kind::TooLarge { len: 12, max: 11 });
    assert_err_with(&limit(0), text, 1, Kind::TooLarge { len: 12, max: 0 });
    // The limit may fall inside a multi-byte character.
    assert_err_with(&limit(2), "#é", 1, Kind::TooLarge { len: 3, max: 2 });

    let at_limit = format!("#{}", "x".repeat(DEFAULT_MAX_BYTES - 1));
    ok(&at_limit);
    assert_err(
        &format!("{at_limit}x"),
        1,
        Kind::TooLarge {
            len: DEFAULT_MAX_BYTES + 1,
            max: DEFAULT_MAX_BYTES,
        },
    );
}

// --- rejected input ---

#[test]
fn rejects_duplicates() {
    assert_err(
        "a = 1\n\na = 1",
        3,
        Kind::DuplicateKey {
            key: s("a"),
            first_line: 1,
        },
    );
    assert_err(
        "[s]\na = 1\n# c\na = 2",
        4,
        Kind::DuplicateKey {
            key: s("a"),
            first_line: 2,
        },
    );
    assert_err(
        "[s]\na = 1\n[t]\n[s]\nb = 2",
        4,
        Kind::DuplicateSection {
            section: s("s"),
            first_line: 1,
        },
    );
    assert_err(
        "\nlimits = 1\n[limits]",
        3,
        Kind::DuplicateSection {
            section: s("limits"),
            first_line: 2,
        },
    );
}

#[test]
fn rejects_unterminated_strings() {
    for text in [
        "\"abc",
        "\"abc # not a comment",
        "\"abc\\\"",
        "\"abc\\",
        "\"",
    ] {
        assert_value_err(text, Kind::UnterminatedString);
        assert_err(&format!("k = {text}"), 1, Kind::UnterminatedString);
        assert_err(&format!("k = {text}\r\n"), 1, Kind::UnterminatedString);
    }
}

#[test]
fn rejects_invalid_escapes() {
    for (text, seq) in [
        (r#""C:\dir""#, r"\d"),
        (r#""\e""#, r"\e"),
        (r#""\x41""#, r"\x"),
        (r#""\'""#, r"\'"),
        (r#""\ ""#, r"\ "),
        (r#""\é""#, r"\é"),
        (r#""\u12""#, r"\u12"),
        (r#""\u12G4""#, r"\u12"),
        (r#""\u+123""#, r"\u"),
        (r#""\u12é""#, r"\u12"),
        (r#""\uD800""#, r"\uD800"),
        (r#""\U00110000""#, r"\U00110000"),
        (r#""\U0041""#, r"\U0041"),
    ] {
        assert_value_err(text, Kind::InvalidEscape(s(seq)));
    }
}

#[test]
fn rejects_missing_parts() {
    assert_err("a = 1\nb =", 2, Kind::MissingValue { key: s("b") });
    assert_err("a = 1\nb = # c\n", 2, Kind::MissingValue { key: s("b") });
    assert_err("b =\n1", 1, Kind::MissingValue { key: s("b") });
    assert_err("a = 1\nb", 2, Kind::ExpectedEquals { key: s("b") });
    assert_err("b 1", 1, Kind::ExpectedEquals { key: s("b") });
    assert_err("b: 1", 1, Kind::InvalidKey(s("b: 1")));
    assert_err("a = 1\n = 2", 2, Kind::InvalidKey(s("= 2")));
    assert_err("a$b = 2", 1, Kind::InvalidKey(s("a$b = 2")));
    assert_err("clé = 2", 1, Kind::InvalidKey(s("clé = 2")));
    assert_err("\u{feff}a = 1", 1, Kind::InvalidKey(s("\u{feff}a = 1")));
}

#[test]
fn rejects_malformed_sections() {
    for header in ["[]", "[ ]", "[a", "[a b]", "[a$]", "[\"a\"]", "["] {
        assert_err(
            &format!("k = 1\n{header}\n"),
            2,
            Kind::InvalidSection(s(header)),
        );
    }
    assert_err("[a] b = 1", 1, Kind::TrailingContent(s("b = 1")));
    assert_err("[a]]", 1, Kind::TrailingContent(s("]")));
}

#[test]
fn rejects_trailing_content() {
    assert_value_err("1 2", Kind::TrailingContent(s("2")));
    assert_value_err("1, 2", Kind::TrailingContent(s(", 2")));
    assert_value_err("\"a\" \"b\"", Kind::TrailingContent(s("\"b\"")));
    assert_value_err("\"a\"b", Kind::TrailingContent(s("b")));
    assert_value_err("[1] x", Kind::TrailingContent(s("x")));
    assert_value_err("true false", Kind::TrailingContent(s("false")));
}

#[test]
fn rejects_bad_values_and_numbers() {
    for text in ["yes", "True", "FALSE", "null", "=1", "$x"] {
        assert_value_err(text, Kind::InvalidValue(s(text)));
    }
    assert_value_err("]", Kind::InvalidValue(s("]")));
    for text in [
        "01",
        "-01",
        "0_1",
        "00.5",
        "1_",
        "1__0",
        "+_1",
        "1.",
        ".5",
        "-.5",
        "1._5",
        "1.5.2",
        "1e",
        "1e+",
        "1e5.0",
        "--1",
        "+-1",
        "+",
        "-",
        "0x",
        "0x_1",
        "0xg",
        "-0x1",
        "0X1",
        "0o7",
        "0b1",
        "1f",
        "12abc",
        "2026-12-22",
        "10:30:00",
        "1é",
    ] {
        assert_value_err(text, Kind::InvalidNumber(s(text)));
    }
    for text in ["nan", "+nan", "inf", "-inf", "Infinity"] {
        assert_value_err(text, Kind::NonFiniteNumber(s(text)));
    }
    for text in [
        "9223372036854775808",
        "-9223372036854775809",
        "0x8000000000000000",
        "1e999",
        "-1e999",
        "1e-999",
    ] {
        assert_value_err(text, Kind::NumberOutOfRange(s(text)));
    }
}

#[test]
fn rejects_malformed_arrays() {
    assert_err("a = 1\nb = [\n  1,\n  2\n", 2, Kind::UnterminatedArray);
    assert_err("b = [", 1, Kind::UnterminatedArray);
    assert_err("b = [1", 1, Kind::UnterminatedArray);
    assert_err("b = [1 2]", 1, Kind::MalformedArray(s("2]")));
    assert_err("b = [,]", 1, Kind::MalformedArray(s(",]")));
    assert_err("b = [1,\n,]", 2, Kind::MalformedArray(s(",]")));
    // An unclosed array is caught where the next entry begins.
    assert_err("b = [\n  1\nc = 2", 3, Kind::MalformedArray(s("c = 2")));
    // Element errors carry the element's own line.
    assert_err(
        "b = [\n  1,\n  \"x\\q\",\n]",
        3,
        Kind::InvalidEscape(s("\\q")),
    );
    assert_err("b = [\n  1,\n  oops,\n]", 3, Kind::InvalidValue(s("oops")));
}

#[test]
fn rejects_toml_outside_the_subset() {
    for (text, what) in [
        ("[[a]]", "arrays of tables are"),
        ("[a.b]", "dotted section names are"),
        ("a.b = 1", "dotted keys are"),
        ("\"a\" = 1", "quoted keys are"),
        ("'a' = 1", "quoted keys are"),
        ("a = 'x'", "literal strings are"),
        ("a = \"\"\"x\"\"\"", "multi-line strings are"),
        ("a = '''x'''", "multi-line strings are"),
        ("a = { b = 1 }", "inline tables are"),
        ("a = [[1]]", "nested arrays are"),
    ] {
        assert_err(&format!("\n{text}\n"), 2, Kind::Unsupported(what));
    }
}

#[test]
fn rejects_control_characters_everywhere() {
    assert_err("a = 1\n# \u{0}", 2, Kind::ControlCharacter('\0'));
    assert_err("a = \"\u{1b}\"", 1, Kind::ControlCharacter('\u{1b}'));
    assert_err("a = 1\n\u{7f}", 2, Kind::ControlCharacter('\u{7f}'));
    assert_err("a = 1\rb = 2", 1, Kind::ControlCharacter('\r'));
    assert_err("a = 1\nb = 2\r", 2, Kind::ControlCharacter('\r'));
}

#[test]
fn every_truncation_of_a_valid_document_returns_without_panicking() {
    let text = "a = \"é\\u00e9\\n\"\r\n[s]\r\nb = [1, 2.5e-3, true,\n \"x\"] # c\n";
    let line_count = text.lines().count();
    for end in (0..text.len()).filter(|&i| text.is_char_boundary(i)) {
        if let Err(e) = parse(&text[..end], &FlatTomlOptions::default()) {
            assert!((1..=line_count).contains(&e.line), "{end}: {e}");
        }
    }
    ok(text);
}

#[test]
fn messages_start_with_the_line_number() {
    let message = |text: &str| {
        parse(text, &FlatTomlOptions::default())
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        message("a = 1\na = 2"),
        "line 2: duplicate key `a`, first defined on line 1"
    );
    assert_eq!(
        message("\n\na = \"\\q\""),
        "line 3: invalid escape sequence \"\\\\q\""
    );
    assert_eq!(
        message("[[a]]"),
        "line 1: arrays of tables are not supported"
    );
}
