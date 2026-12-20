use reflect::ident_case::{
    Case, SplitOptions, convert, detect, display_name, is_valid_rust_ident, split_words,
    split_words_with, to_rust_field,
};

#[test]
fn round_trip_snake_case() {
    let input = "hello_world_example";
    assert_eq!(convert(input, Case::Snake), "hello_world_example");
    assert_eq!(convert(&convert(input, Case::Camel), Case::Snake), input);
    assert_eq!(convert(&convert(input, Case::Pascal), Case::Snake), input);
    assert_eq!(convert(&convert(input, Case::Kebab), Case::Snake), input);
    assert_eq!(
        convert(&convert(input, Case::ScreamingSnake), Case::Snake),
        input
    );
}

#[test]
fn round_trip_camel_case() {
    let input = "helloWorldExample";
    assert_eq!(convert(input, Case::Camel), input);
    assert_eq!(convert(&convert(input, Case::Snake), Case::Camel), input);
    assert_eq!(convert(&convert(input, Case::Pascal), Case::Camel), input);
    assert_eq!(convert(&convert(input, Case::Kebab), Case::Camel), input);
    assert_eq!(
        convert(&convert(input, Case::ScreamingSnake), Case::Camel),
        input
    );
}

#[test]
fn round_trip_pascal_case() {
    let input = "HelloWorldExample";
    assert_eq!(convert(input, Case::Pascal), input);
    assert_eq!(convert(&convert(input, Case::Snake), Case::Pascal), input);
    assert_eq!(convert(&convert(input, Case::Camel), Case::Pascal), input);
    assert_eq!(convert(&convert(input, Case::Kebab), Case::Pascal), input);
    assert_eq!(
        convert(&convert(input, Case::ScreamingSnake), Case::Pascal),
        input
    );
}

#[test]
fn round_trip_kebab_case() {
    let input = "hello-world-example";
    assert_eq!(convert(input, Case::Kebab), input);
    assert_eq!(convert(&convert(input, Case::Snake), Case::Kebab), input);
    assert_eq!(convert(&convert(input, Case::Camel), Case::Kebab), input);
    assert_eq!(convert(&convert(input, Case::Pascal), Case::Kebab), input);
    assert_eq!(
        convert(&convert(input, Case::ScreamingSnake), Case::Kebab),
        input
    );
}

#[test]
fn round_trip_screaming_snake_case() {
    let input = "HELLO_WORLD_EXAMPLE";
    assert_eq!(convert(input, Case::ScreamingSnake), input);
    assert_eq!(
        convert(&convert(input, Case::Snake), Case::ScreamingSnake),
        input
    );
    assert_eq!(
        convert(&convert(input, Case::Camel), Case::ScreamingSnake),
        input
    );
    assert_eq!(
        convert(&convert(input, Case::Pascal), Case::ScreamingSnake),
        input
    );
    assert_eq!(
        convert(&convert(input, Case::Kebab), Case::ScreamingSnake),
        input
    );
}

#[test]
fn convert_title_sentence_lower_upper() {
    assert_eq!(convert("field_of_view", Case::Title), "Field Of View");
    assert_eq!(convert("field_of_view", Case::Sentence), "Field of view");
    assert_eq!(convert("fieldOfView", Case::Lower), "field of view");
    assert_eq!(convert("fieldOfView", Case::Upper), "FIELD OF VIEW");
}

#[test]
fn split_acronym_boundaries() {
    assert_eq!(split_words("HTTPServer"), vec!["HTTP", "Server"]);
    assert_eq!(
        split_words("parseHTTPResponse"),
        vec!["parse", "HTTP", "Response"]
    );
    assert_eq!(
        split_words("XMLHttpRequest"),
        vec!["XML", "Http", "Request"]
    );
    assert_eq!(split_words("FOO"), vec!["FOO"]);
    assert_eq!(split_words("AValue"), vec!["A", "Value"]);
}

#[test]
fn split_digit_boundaries_default() {
    assert_eq!(split_words("vec3Length"), vec!["vec", "3", "Length"]);
    assert_eq!(split_words("uv2Offset"), vec!["uv", "2", "Offset"]);
    assert_eq!(split_words("Vec3"), vec!["Vec", "3"]);
    assert_eq!(split_words("mat4x4"), vec!["mat", "4", "x", "4"]);
    assert_eq!(split_words("HTTP2Server"), vec!["HTTP", "2", "Server"]);
}

#[test]
fn split_digit_boundaries_attached() {
    let opts = SplitOptions {
        digits_attach: true,
    };
    assert_eq!(split_words_with("vec3Length", opts), vec!["vec3", "Length"]);
    assert_eq!(split_words_with("uv2Offset", opts), vec!["uv2", "Offset"]);
    assert_eq!(split_words_with("Vec3", opts), vec!["Vec3"]);
    assert_eq!(split_words_with("mat4x4", opts), vec!["mat4x4"]);
    assert_eq!(split_words_with("3DModel", opts), vec!["3D", "Model"]);
    assert_eq!(split_words_with("3d", opts), vec!["3d"]);
}

#[test]
fn split_leading_and_trailing_separators() {
    assert_eq!(split_words("_foo_"), vec!["foo"]);
    assert_eq!(split_words("-bar-"), vec!["bar"]);
    assert_eq!(split_words("  baz  "), vec!["baz"]);
    assert_eq!(split_words(".qux."), vec!["qux"]);
    assert_eq!(split_words("___---...   "), Vec::<String>::new());
}

#[test]
fn split_consecutive_and_mixed_separators() {
    assert_eq!(
        split_words("foo__bar--baz  qux..end"),
        vec!["foo", "bar", "baz", "qux", "end"]
    );
    assert_eq!(split_words("a._- b"), vec!["a", "b"]);
}

#[test]
fn empty_string_behavior() {
    assert_eq!(split_words(""), Vec::<String>::new());
    for case in [
        Case::Snake,
        Case::ScreamingSnake,
        Case::Camel,
        Case::Pascal,
        Case::Kebab,
        Case::Title,
        Case::Sentence,
        Case::Lower,
        Case::Upper,
    ] {
        assert_eq!(convert("", case), "");
    }
    assert_eq!(detect(""), None);
    assert_eq!(display_name(""), "");
    assert!(!is_valid_rust_ident(""));
    assert_eq!(to_rust_field(""), "_");
}

#[test]
fn single_char_behavior() {
    assert_eq!(split_words("a"), vec!["a"]);
    assert_eq!(split_words("A"), vec!["A"]);
    assert_eq!(split_words("7"), vec!["7"]);
    assert_eq!(convert("a", Case::Upper), "A");
    assert_eq!(convert("A", Case::Lower), "a");
    assert_eq!(convert("a", Case::Pascal), "A");
    assert_eq!(convert("A", Case::Camel), "a");
    assert_eq!(detect("a"), Some(Case::Lower));
    assert_eq!(detect("A"), Some(Case::Upper));
    assert_eq!(detect("7"), None);
    assert_eq!(detect("_"), None);
    assert_eq!(display_name("x"), "X");
}

#[test]
fn detect_each_case() {
    assert_eq!(detect("foo_bar_baz"), Some(Case::Snake));
    assert_eq!(detect("FOO_BAR_BAZ"), Some(Case::ScreamingSnake));
    assert_eq!(detect("fooBarBaz"), Some(Case::Camel));
    assert_eq!(detect("FooBarBaz"), Some(Case::Pascal));
    assert_eq!(detect("foo-bar-baz"), Some(Case::Kebab));
    assert_eq!(detect("Foo Bar Baz"), Some(Case::Title));
    assert_eq!(detect("Foo bar baz"), Some(Case::Sentence));
    assert_eq!(detect("foo bar baz"), Some(Case::Lower));
    assert_eq!(detect("FOO BAR BAZ"), Some(Case::Upper));
}

#[test]
fn detect_matches_converted_output_for_all_cases() {
    let all_cases = [
        Case::Snake,
        Case::ScreamingSnake,
        Case::Camel,
        Case::Pascal,
        Case::Kebab,
        Case::Title,
        Case::Sentence,
        Case::Lower,
        Case::Upper,
    ];
    for case in all_cases {
        let converted = convert("alpha_beta_gamma", case);
        assert_eq!(
            detect(&converted),
            Some(case),
            "detect({converted:?}) should be {case:?}"
        );
    }
}

#[test]
fn detect_ambiguous_and_mixed_inputs() {
    assert_eq!(detect("abc"), Some(Case::Lower));
    assert_eq!(detect("ABC"), Some(Case::Upper));
    assert_eq!(detect("a_B"), None);
    assert_eq!(detect("foo_Bar"), None);
    assert_eq!(detect("foo_bar-baz"), None);
    assert_eq!(detect("foo bar_baz"), None);
    assert_eq!(detect("_foo"), None);
    assert_eq!(detect("foo_"), None);
    assert_eq!(detect("foo__bar"), None);
    assert_eq!(detect("foo.bar"), None);
    assert_eq!(detect("FOO-BAR"), None);
    assert_eq!(detect("Foo bar Baz"), None);
    assert_eq!(detect("foo Bar"), None);
    assert_eq!(detect("FooBar baz"), None);
    assert_eq!(detect("123_456"), None);
    assert_eq!(detect("3dModel"), None);
    assert_eq!(detect("foo\tbar"), None);
}

#[test]
fn display_name_strips_prefixes_and_preserves_acronyms() {
    assert_eq!(display_name("m_fieldOfView"), "Field Of View");
    assert_eq!(display_name("uv_scale"), "UV Scale");
    assert_eq!(display_name("r#type"), "Type");
    assert_eq!(display_name("_entity_id"), "Entity ID");
    assert_eq!(display_name("rgb_color"), "RGB Color");
    assert_eq!(display_name("hdr_exposure"), "HDR Exposure");
    assert_eq!(display_name("lod_bias"), "LOD Bias");
    assert_eq!(display_name("camera_fov"), "Camera FOV");
    assert_eq!(display_name("m_"), "");
    assert_eq!(display_name("r#"), "");
    assert_eq!(display_name("_"), "");
    assert_eq!(display_name("model_count"), "Model Count");
}

#[test]
fn is_valid_rust_ident_checks_ascii_and_keywords() {
    assert!(is_valid_rust_ident("foo"));
    assert!(is_valid_rust_ident("_foo"));
    assert!(is_valid_rust_ident("foo_bar_123"));
    assert!(is_valid_rust_ident("_3d"));
    assert!(is_valid_rust_ident("CamelCase"));

    assert!(!is_valid_rust_ident(""));
    assert!(!is_valid_rust_ident("_"));
    assert!(!is_valid_rust_ident("3d"));
    assert!(!is_valid_rust_ident("foo-bar"));
    assert!(!is_valid_rust_ident("foo bar"));
    assert!(!is_valid_rust_ident("r#type"));
    assert!(!is_valid_rust_ident("größe_wert"));

    // Rust 2021 strict and reserved keywords
    for kw in [
        "Self", "abstract", "as", "async", "await", "become", "box", "break", "const", "continue",
        "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "if",
        "impl", "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv",
        "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "try",
        "type", "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
    ] {
        assert!(!is_valid_rust_ident(kw), "keyword {kw:?} must be rejected");
    }
}

#[test]
fn to_rust_field_keywords_digits_and_empty() {
    assert_eq!(to_rust_field("type"), "r#type");
    assert_eq!(to_rust_field("Type"), "r#type");
    assert_eq!(to_rust_field("match"), "r#match");
    assert_eq!(to_rust_field("async"), "r#async");
    assert_eq!(to_rust_field("yield"), "r#yield");
    assert_eq!(to_rust_field("Self"), "self_");
    assert_eq!(to_rust_field("self"), "self_");
    assert_eq!(to_rust_field("super"), "super_");
    assert_eq!(to_rust_field("crate"), "crate_");
    assert_eq!(to_rust_field("r#Self"), "self_");
    assert_eq!(to_rust_field("r#self"), "self_");
    assert_eq!(to_rust_field("r#super"), "super_");
    assert_eq!(to_rust_field("r#crate"), "crate_");
    for input in ["Self", "self", "super", "crate"] {
        assert!(is_valid_rust_ident(&to_rust_field(input)));
    }
    assert_eq!(to_rust_field("r#type"), "r#type");
    assert_eq!(to_rust_field("r#normal"), "normal");

    assert_eq!(to_rust_field("3d"), "_3d");
    assert_eq!(to_rust_field("3D"), "_3d");
    assert_eq!(to_rust_field("123"), "_123");
    assert_eq!(to_rust_field("vec3Length"), "vec3_length");
    assert_eq!(to_rust_field("uv2Offset"), "uv2_offset");

    assert_eq!(to_rust_field(""), "_");
    assert_eq!(to_rust_field("___"), "_");
    assert_eq!(to_rust_field("r#"), "_");
    assert_eq!(to_rust_field("FieldOfView"), "field_of_view");
}

#[test]
fn unicode_passthrough_and_deterministic_mapping() {
    assert_eq!(split_words("größe_wert"), vec!["größe", "wert"]);
    assert_eq!(convert("größe_wert", Case::Snake), "größe_wert");
    assert_eq!(convert("größe_wert", Case::Pascal), "GrößeWert");
    assert_eq!(convert("größe_wert", Case::Title), "Größe Wert");
    assert_eq!(convert("größe_wert", Case::Upper), "GRÖSSE WERT");
    assert_eq!(detect("größe_wert"), Some(Case::Snake));
    assert_eq!(display_name("größe_wert"), "Größe Wert");
    assert_eq!(to_rust_field("größe_wert"), "größe_wert");
    assert!(!is_valid_rust_ident("größe_wert"));

    assert_eq!(split_words("größeWert"), vec!["größe", "Wert"]);
}

#[test]
fn convert_is_idempotent() {
    let inputs = [
        "",
        "a",
        "A",
        "hello_world",
        "parseHTTPResponse",
        "XMLHttpRequest",
        "vec3Length",
        "uv2Offset",
        "Vec3",
        "mat4x4",
        "__leading__and__trailing__",
        "größe_wert",
        "m_fieldOfView",
        "FOO-BAR.baz qux",
    ];
    let cases = [
        Case::Snake,
        Case::ScreamingSnake,
        Case::Camel,
        Case::Pascal,
        Case::Kebab,
        Case::Title,
        Case::Sentence,
        Case::Lower,
        Case::Upper,
    ];
    for input in inputs {
        for case in cases {
            let once = convert(input, case);
            let twice = convert(&once, case);
            assert_eq!(
                once, twice,
                "convert({input:?}, {case:?}) is not idempotent: {once:?} -> {twice:?}"
            );
        }
    }
}

#[test]
fn to_rust_field_sanitizes_punctuation() {
    assert_eq!(to_rust_field("foo::bar"), "foo_bar");
    assert_eq!(to_rust_field("a+b"), "a_b");
    assert_eq!(to_rust_field("x@y"), "x_y");
    assert_eq!(to_rust_field("(foo)"), "foo");
    assert_eq!(to_rust_field("foo[0]"), "foo_0");
    assert_eq!(to_rust_field("a++b--c"), "a_b_c");
    assert_eq!(to_rust_field("3+foo"), "_3_foo");
    assert_eq!(to_rust_field(":::"), "_");
    assert_eq!(to_rust_field("!@#$%"), "_");
    assert_eq!(to_rust_field("self!"), "self_");
    assert_eq!(to_rust_field("type!"), "r#type");
    assert_eq!(to_rust_field("foo::BarBaz"), "foo_bar_baz");
    assert_eq!(to_rust_field("r#a+b"), "a_b");

    for input in [
        "foo::bar",
        "a+b",
        "x@y",
        "(foo)",
        "foo[0]",
        "a++b--c",
        "3+foo",
        "self!",
        "foo::BarBaz",
        "r#a+b",
    ] {
        let field = to_rust_field(input);
        assert!(
            is_valid_rust_ident(&field),
            "to_rust_field({input:?}) produced invalid ident {field:?}"
        );
    }
}

#[test]
fn detect_handles_numeric_words_in_title_and_sentence() {
    assert_eq!(detect("Vec 3 Length"), Some(Case::Title));
    assert_eq!(detect("Vec 3 length"), Some(Case::Sentence));
    assert_eq!(detect("vec 3 length"), Some(Case::Lower));
    assert_eq!(detect("VEC 3 LENGTH"), Some(Case::Upper));
    assert_eq!(detect("vec_3_length"), Some(Case::Snake));
    assert_eq!(detect("VEC_3_LENGTH"), Some(Case::ScreamingSnake));
    assert_eq!(detect("vec-3-length"), Some(Case::Kebab));
}
