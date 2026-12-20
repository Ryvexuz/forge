//! Tests for `semantic_index::ident_words`.

use semantic_index::ident_words::{
    acronym, split_words, subword_match, to_camel, to_pascal, to_snake,
};

fn vec_s(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn split_snake_case() {
    assert_eq!(split_words("snake_case"), vec_s(&["snake", "case"]));
    assert_eq!(
        split_words("get_value_mut"),
        vec_s(&["get", "value", "mut"])
    );
}

#[test]
fn split_camel_case() {
    assert_eq!(split_words("camelCase"), vec_s(&["camel", "case"]));
    assert_eq!(split_words("getValueMut"), vec_s(&["get", "value", "mut"]));
}

#[test]
fn split_pascal_case() {
    assert_eq!(split_words("PascalCase"), vec_s(&["pascal", "case"]));
    assert_eq!(
        split_words("SemanticIndexBuilder"),
        vec_s(&["semantic", "index", "builder"])
    );
}

#[test]
fn split_screaming_snake() {
    assert_eq!(
        split_words("SCREAMING_SNAKE"),
        vec_s(&["screaming", "snake"])
    );
    assert_eq!(
        split_words("MAX_BUFFER_SIZE"),
        vec_s(&["max", "buffer", "size"])
    );
}

#[test]
fn split_acronyms() {
    assert_eq!(split_words("HTTPServer"), vec_s(&["http", "server"]));
    assert_eq!(
        split_words("parseHTTPResponse2"),
        vec_s(&["parse", "http", "response", "2"])
    );
    assert_eq!(
        split_words("XMLHttpRequest"),
        vec_s(&["xml", "http", "request"])
    );
    assert_eq!(split_words("getURL"), vec_s(&["get", "url"]));
    assert_eq!(split_words("IOError"), vec_s(&["io", "error"]));
}

#[test]
fn split_digits() {
    assert_eq!(split_words("vec3_len"), vec_s(&["vec", "3", "len"]));
    assert_eq!(split_words("utf8Decode"), vec_s(&["utf", "8", "decode"]));
    assert_eq!(split_words("x12y34"), vec_s(&["x", "12", "y", "34"]));
    assert_eq!(split_words("HTML5Parser"), vec_s(&["html", "5", "parser"]));
    assert_eq!(split_words("2fast4u"), vec_s(&["2", "fast", "4", "u"]));
}

#[test]
fn split_kebab_case() {
    assert_eq!(split_words("kebab-case"), vec_s(&["kebab", "case"]));
    assert_eq!(
        split_words("my-kebab-ident-2"),
        vec_s(&["my", "kebab", "ident", "2"])
    );
}

#[test]
fn split_leading_trailing_and_double_underscores() {
    assert_eq!(split_words("_leading"), vec_s(&["leading"]));
    assert_eq!(split_words("trailing_"), vec_s(&["trailing"]));
    assert_eq!(
        split_words("__double__underscore__"),
        vec_s(&["double", "underscore"])
    );
    assert_eq!(split_words("___a___b___"), vec_s(&["a", "b"]));
    assert_eq!(split_words("--a--b--"), vec_s(&["a", "b"]));
}

#[test]
fn empty_and_separator_only_inputs() {
    assert!(split_words("").is_empty());
    assert!(split_words("___").is_empty());
    assert!(split_words("---").is_empty());
    assert!(split_words(" _ - ").is_empty());

    assert_eq!(to_snake(""), "");
    assert_eq!(to_camel(""), "");
    assert_eq!(to_pascal(""), "");
    assert_eq!(acronym(""), "");
    assert_eq!(to_snake("___"), "");
    assert_eq!(to_camel("___"), "");
    assert_eq!(to_pascal("___"), "");
    assert_eq!(acronym("___"), "");
}

#[test]
fn single_char_inputs() {
    assert_eq!(split_words("a"), vec_s(&["a"]));
    assert_eq!(split_words("A"), vec_s(&["a"]));
    assert_eq!(split_words("7"), vec_s(&["7"]));
    assert!(split_words("_").is_empty());
    assert!(split_words("-").is_empty());

    assert_eq!(to_snake("A"), "a");
    assert_eq!(to_camel("A"), "a");
    assert_eq!(to_pascal("a"), "A");
    assert_eq!(acronym("Z"), "z");
}

#[test]
fn unicode_non_ascii_letters() {
    assert_eq!(split_words("ÜberCase"), vec_s(&["über", "case"]));
    assert_eq!(to_snake("ÜberCase"), "über_case");
    assert_eq!(to_camel("ÜberCase"), "überCase");
    assert_eq!(to_pascal("ÜberCase"), "ÜberCase");
    assert_eq!(acronym("ÜberCase"), "üc");

    assert_eq!(split_words("café_latte"), vec_s(&["café", "latte"]));
    assert_eq!(split_words("αβGamma"), vec_s(&["αβ", "gamma"]));
}

#[test]
fn case_conversion_golden_table() {
    let rows: [(&str, &str, &str, &str); 10] = [
        ("snake_case", "snake_case", "snakeCase", "SnakeCase"),
        ("camelCase", "camel_case", "camelCase", "CamelCase"),
        ("PascalCase", "pascal_case", "pascalCase", "PascalCase"),
        (
            "SCREAMING_SNAKE",
            "screaming_snake",
            "screamingSnake",
            "ScreamingSnake",
        ),
        ("HTTPServer", "http_server", "httpServer", "HttpServer"),
        (
            "parseHTTPResponse2",
            "parse_http_response_2",
            "parseHttpResponse2",
            "ParseHttpResponse2",
        ),
        ("vec3_len", "vec_3_len", "vec3Len", "Vec3Len"),
        ("utf8Decode", "utf_8_decode", "utf8Decode", "Utf8Decode"),
        ("kebab-case", "kebab_case", "kebabCase", "KebabCase"),
        ("ÜberCase", "über_case", "überCase", "ÜberCase"),
    ];

    for (input, want_snake, want_camel, want_pascal) in rows {
        assert_eq!(to_snake(input), want_snake, "to_snake({input:?})");
        assert_eq!(to_camel(input), want_camel, "to_camel({input:?})");
        assert_eq!(to_pascal(input), want_pascal, "to_pascal({input:?})");
    }
}

#[test]
fn to_snake_is_idempotent() {
    let samples = [
        "",
        "___",
        "a",
        "snake_case",
        "camelCase",
        "PascalCase",
        "SCREAMING_SNAKE",
        "HTTPServer",
        "parseHTTPResponse2",
        "vec3_len",
        "utf8Decode",
        "kebab-case",
        "__leading_and_trailing__",
        "ÜberCase",
    ];

    for sample in samples {
        let once = to_snake(sample);
        let twice = to_snake(&once);
        assert_eq!(once, twice, "to_snake idempotence for {sample:?}");
    }
}

#[test]
fn split_words_round_trips_through_to_snake() {
    let samples = [
        "",
        "___",
        "x",
        "snake_case",
        "camelCase",
        "PascalCase",
        "SCREAMING_SNAKE",
        "HTTPServer",
        "parseHTTPResponse2",
        "vec3_len",
        "utf8Decode",
        "kebab-case",
        "__double__bar__",
        "ÜberCase",
        "XMLHttpRequest2",
    ];

    for sample in samples {
        let words = split_words(sample);
        assert_eq!(
            split_words(&to_snake(sample)),
            words,
            "round-trip failed for {sample:?}"
        );
    }
}

#[test]
fn acronym_extraction() {
    assert_eq!(acronym("get_value_mut"), "gvm");
    assert_eq!(acronym("HTTPServer"), "hs");
    assert_eq!(acronym("parseHTTPResponse2"), "phr2");
    assert_eq!(acronym("camelCase"), "cc");
    assert_eq!(acronym("SCREAMING_SNAKE_CASE"), "ssc");
    assert_eq!(acronym("single"), "s");
    assert_eq!(acronym(""), "");
}

#[test]
fn subword_prefix_match() {
    let score = subword_match("get val", "get_value_mut");
    assert!(score.is_some(), "\"get val\" should match get_value_mut");
    assert_eq!(score, Some(1000 - 10 - 5));

    assert!(subword_match("get val", "getValueMut").is_some());
    assert!(subword_match("getVal", "get_value_mut").is_some());
    assert!(subword_match("parse http resp", "parseHTTPResponse2").is_some());
}

#[test]
fn subword_acronym_match() {
    let score = subword_match("gvm", "get_value_mut");
    assert!(score.is_some(), "\"gvm\" should match get_value_mut");
    // 0 skipped words, 11 - 3 = 8 unmatched chars.
    assert_eq!(score, Some(1000 - 8));

    assert_eq!(subword_match("GVM", "get_value_mut"), score);
    assert_eq!(subword_match("hs", "HTTPServer"), Some(1000 - 8));
    assert_eq!(subword_match("phr2", "parseHTTPResponse2"), Some(1000 - 14));
}

#[test]
fn subword_order_sensitive_non_match() {
    assert_eq!(subword_match("val get", "get_value_mut"), None);
    assert_eq!(subword_match("mut val", "get_value_mut"), None);
    assert_eq!(subword_match("mut get", "get_value_mut"), None);
    assert_eq!(subword_match("server http", "HTTPServer"), None);
    assert_eq!(subword_match("mvg", "get_value_mut"), None);
}

#[test]
fn subword_empty_and_separator_queries_return_none() {
    assert_eq!(subword_match("", "get_value_mut"), None);
    assert_eq!(subword_match("get", ""), None);
    assert_eq!(subword_match("", ""), None);
    assert_eq!(subword_match("   ", "get_value_mut"), None);
    assert_eq!(subword_match("___", "get_value_mut"), None);
    assert_eq!(subword_match("get", "___"), None);
}

#[test]
fn subword_scores_ordered_exact_beats_skipped() {
    let exact = subword_match("get value", "get_value").expect("exact match");
    let prefix = subword_match("get val", "get_value").expect("prefix match");
    let trailing_skipped = subword_match("get val", "get_value_mut").expect("trailing skip");
    let middle_skipped = subword_match("get val", "get_current_value").expect("middle skip");
    let double_skipped = subword_match("get val", "try_get_current_value").expect("double skip");

    assert_eq!(exact, 1000);
    assert!(exact > prefix, "exact ({exact}) > prefix ({prefix})");
    assert!(
        prefix > trailing_skipped,
        "prefix ({prefix}) > trailing_skipped ({trailing_skipped})"
    );
    assert!(
        trailing_skipped > middle_skipped,
        "trailing_skipped ({trailing_skipped}) > middle_skipped ({middle_skipped})"
    );
    assert!(
        middle_skipped > double_skipped,
        "middle_skipped ({middle_skipped}) > double_skipped ({double_skipped})"
    );

    let exact_gm = subword_match("get mut", "get_mut").expect("exact get_mut");
    let skipped_gm = subword_match("get mut", "get_value_mut").expect("skipped get_value_mut");
    assert!(exact_gm > skipped_gm);
}

#[test]
fn subword_case_insensitive() {
    assert_eq!(
        subword_match("GET VAL", "get_value_mut"),
        subword_match("get val", "get_value_mut")
    );
    assert_eq!(subword_match("http server", "HTTPServer"), Some(1000));
    assert_eq!(subword_match("über case", "ÜberCase"), Some(1000));
    assert_eq!(subword_match("üc", "ÜberCase"), Some(1000 - 6));
    assert_eq!(subword_match("ÜC", "ÜberCase"), Some(1000 - 6));
}

#[test]
fn subword_score_saturates_at_zero() {
    // 150 words of 10 chars each: penalty far exceeds 1000.
    let mut long_ident = String::from("target");
    for i in 0..150 {
        long_ident.push_str(&format!("_word{i:04}"));
    }
    assert_eq!(subword_match("target", &long_ident), Some(0));

    // Single very long word (> 1000 unmatched chars).
    let long_word = format!("abc{}", "z".repeat(1200));
    assert_eq!(subword_match("abc", &long_word), Some(0));
}

#[test]
fn subword_partial_acronym_and_non_prefix_do_not_match() {
    // Partial acronym is not an acronym match and does not prefix any word.
    assert_eq!(subword_match("gv", "get_value_mut"), None);
    // Mid-word substring is not a word prefix.
    assert_eq!(subword_match("alue", "get_value_mut"), None);
    // More query words than identifier words.
    assert_eq!(subword_match("get value mut extra", "get_value_mut"), None);
}

#[test]
fn invariant_no_empty_words_and_deterministic() {
    let inputs = [
        "",
        "_",
        "__--__",
        "a",
        "A",
        "0",
        "HTTPServer",
        "parseHTTPResponse2",
        "vec3_len",
        "utf8Decode",
        "kebab-case",
        "ÜberCase",
        "foo::bar::baz",
        "  spaced  words  ",
    ];

    for input in inputs {
        let first = split_words(input);
        let second = split_words(input);
        assert_eq!(first, second, "split_words must be deterministic");
        assert!(
            first.iter().all(|w| !w.is_empty()),
            "output must never contain empty words for {input:?}"
        );
    }
}
