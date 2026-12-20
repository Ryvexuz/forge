use text::list_numbering::{
    NumberStyle, NumberingError, format_marker, format_with_suffix, outline_label, parse_marker,
};

#[test]
fn decimal_zero_one_and_max() {
    assert_eq!(format_marker(0, NumberStyle::Decimal), Ok("0".to_string()));
    assert_eq!(format_marker(1, NumberStyle::Decimal), Ok("1".to_string()));
    assert_eq!(
        format_marker(u32::MAX, NumberStyle::Decimal),
        Ok("4294967295".to_string())
    );

    assert_eq!(parse_marker("0", NumberStyle::Decimal), Ok(0));
    assert_eq!(parse_marker("1", NumberStyle::Decimal), Ok(1));
    assert_eq!(
        parse_marker("4294967295", NumberStyle::Decimal),
        Ok(u32::MAX)
    );
}

#[test]
fn decimal_overflow_rejected() {
    assert_eq!(
        parse_marker("4294967296", NumberStyle::Decimal),
        Err(NumberingError::Overflow)
    );
    assert_eq!(
        parse_marker("99999999999999999999", NumberStyle::Decimal),
        Err(NumberingError::Overflow)
    );
    assert_eq!(
        parse_marker("4294967296", NumberStyle::DecimalLeadingZero { width: 3 }),
        Err(NumberingError::Overflow)
    );
}

#[test]
fn leading_zero_width_three() {
    let style = NumberStyle::DecimalLeadingZero { width: 3 };
    assert_eq!(format_marker(0, style), Ok("000".to_string()));
    assert_eq!(format_marker(7, style), Ok("007".to_string()));
    assert_eq!(format_marker(42, style), Ok("042".to_string()));
    assert_eq!(format_marker(999, style), Ok("999".to_string()));
    assert_eq!(format_marker(1234, style), Ok("1234".to_string()));

    assert_eq!(parse_marker("000", style), Ok(0));
    assert_eq!(parse_marker("007", style), Ok(7));
    assert_eq!(parse_marker("1234", style), Ok(1234));
}

#[test]
fn leading_zero_boundary_widths() {
    let w0 = NumberStyle::DecimalLeadingZero { width: 0 };
    assert_eq!(format_marker(0, w0), Ok("0".to_string()));
    assert_eq!(format_marker(7, w0), Ok("7".to_string()));
    assert_eq!(parse_marker("7", w0), Ok(7));

    let w10 = NumberStyle::DecimalLeadingZero { width: 10 };
    assert_eq!(format_marker(0, w10), Ok("0000000000".to_string()));
    assert_eq!(format_marker(42, w10), Ok("0000000042".to_string()));
    assert_eq!(format_marker(u32::MAX, w10), Ok("4294967295".to_string()));
    assert_eq!(parse_marker("0000000042", w10), Ok(42));
    assert_eq!(parse_marker("4294967295", w10), Ok(u32::MAX));
}

#[test]
fn leading_zero_width_too_large_rejected() {
    for width in [11u8, 12, 64, u8::MAX] {
        let style = NumberStyle::DecimalLeadingZero { width };
        assert_eq!(format_marker(1, style), Err(NumberingError::WidthTooLarge));
        assert_eq!(format_marker(0, style), Err(NumberingError::WidthTooLarge));
        assert_eq!(parse_marker("1", style), Err(NumberingError::WidthTooLarge));
        assert_eq!(parse_marker("", style), Err(NumberingError::WidthTooLarge));
    }
}

#[test]
fn roman_upper_goldens() {
    let cases = [
        (1, "I"),
        (4, "IV"),
        (9, "IX"),
        (14, "XIV"),
        (40, "XL"),
        (90, "XC"),
        (400, "CD"),
        (900, "CM"),
        (1994, "MCMXCIV"),
        (3888, "MMMDCCCLXXXVIII"),
        (3999, "MMMCMXCIX"),
    ];
    for (n, expected) in cases {
        assert_eq!(
            format_marker(n, NumberStyle::UpperRoman),
            Ok(expected.to_string()),
            "n={n}"
        );
        assert_eq!(
            parse_marker(expected, NumberStyle::UpperRoman),
            Ok(n),
            "s={expected}"
        );
    }
}

#[test]
fn roman_lower_goldens() {
    let cases = [
        (1, "i"),
        (4, "iv"),
        (9, "ix"),
        (14, "xiv"),
        (40, "xl"),
        (90, "xc"),
        (400, "cd"),
        (900, "cm"),
        (1994, "mcmxciv"),
        (3888, "mmmdccclxxxviii"),
        (3999, "mmmcmxcix"),
    ];
    for (n, expected) in cases {
        assert_eq!(
            format_marker(n, NumberStyle::LowerRoman),
            Ok(expected.to_string()),
            "n={n}"
        );
        assert_eq!(
            parse_marker(expected, NumberStyle::LowerRoman),
            Ok(n),
            "s={expected}"
        );
    }
}

#[test]
fn roman_zero_and_out_of_range_rejected() {
    for style in [NumberStyle::UpperRoman, NumberStyle::LowerRoman] {
        assert_eq!(format_marker(0, style), Err(NumberingError::Zero));
        assert_eq!(
            format_marker(4000, style),
            Err(NumberingError::RomanOutOfRange(4000))
        );
        assert_eq!(
            format_marker(u32::MAX, style),
            Err(NumberingError::RomanOutOfRange(u32::MAX))
        );
    }
}

#[test]
fn roman_exhaustive_roundtrip() {
    for n in 1..=3999u32 {
        let upper = format_marker(n, NumberStyle::UpperRoman).expect("valid upper roman");
        assert_eq!(
            parse_marker(&upper, NumberStyle::UpperRoman),
            Ok(n),
            "upper roundtrip failed for {n} ({upper})"
        );
        let lower = format_marker(n, NumberStyle::LowerRoman).expect("valid lower roman");
        assert_eq!(lower, upper.to_ascii_lowercase());
        assert_eq!(
            parse_marker(&lower, NumberStyle::LowerRoman),
            Ok(n),
            "lower roundtrip failed for {n} ({lower})"
        );
    }
}

#[test]
fn roman_non_canonical_rejected() {
    let upper_bad = [
        "IIII",
        "VX",
        "IC",
        "MMMM",
        "VV",
        "LL",
        "DD",
        "IL",
        "XD",
        "XM",
        "IM",
        "IIV",
        "IIX",
        "IVI",
        "IXI",
        "IVX",
        "IIM",
        "IVIV",
        "CMC",
        "IIIIIIIIIIIIIIII",
    ];
    for s in upper_bad {
        assert_eq!(
            parse_marker(s, NumberStyle::UpperRoman),
            Err(NumberingError::NonCanonicalRoman),
            "expected NonCanonicalRoman for {s}"
        );
        let lower = s.to_ascii_lowercase();
        assert_eq!(
            parse_marker(&lower, NumberStyle::LowerRoman),
            Err(NumberingError::NonCanonicalRoman),
            "expected NonCanonicalRoman for {lower}"
        );
    }
}

#[test]
fn alpha_lower_goldens() {
    let cases = [
        (1, "a"),
        (26, "z"),
        (27, "aa"),
        (52, "az"),
        (53, "ba"),
        (702, "zz"),
        (703, "aaa"),
        (18278, "zzz"),
        (18279, "aaaa"),
        (u32::MAX, "mwlqkwu"),
    ];
    for (n, expected) in cases {
        assert_eq!(
            format_marker(n, NumberStyle::LowerAlpha),
            Ok(expected.to_string()),
            "n={n}"
        );
        assert_eq!(
            parse_marker(expected, NumberStyle::LowerAlpha),
            Ok(n),
            "s={expected}"
        );
    }
}

#[test]
fn alpha_upper_goldens() {
    let cases = [
        (1, "A"),
        (26, "Z"),
        (27, "AA"),
        (52, "AZ"),
        (53, "BA"),
        (702, "ZZ"),
        (703, "AAA"),
        (u32::MAX, "MWLQKWU"),
    ];
    for (n, expected) in cases {
        assert_eq!(
            format_marker(n, NumberStyle::UpperAlpha),
            Ok(expected.to_string()),
            "n={n}"
        );
        assert_eq!(
            parse_marker(expected, NumberStyle::UpperAlpha),
            Ok(n),
            "s={expected}"
        );
    }
}

#[test]
fn alpha_zero_rejected() {
    assert_eq!(
        format_marker(0, NumberStyle::LowerAlpha),
        Err(NumberingError::Zero)
    );
    assert_eq!(
        format_marker(0, NumberStyle::UpperAlpha),
        Err(NumberingError::Zero)
    );
}

#[test]
fn alpha_exhaustive_roundtrip_to_20000() {
    for n in 1..=20_000u32 {
        let lower = format_marker(n, NumberStyle::LowerAlpha).expect("valid lower alpha");
        assert_eq!(
            parse_marker(&lower, NumberStyle::LowerAlpha),
            Ok(n),
            "lower roundtrip failed for {n} ({lower})"
        );
        let upper = format_marker(n, NumberStyle::UpperAlpha).expect("valid upper alpha");
        assert_eq!(upper, lower.to_ascii_uppercase());
        assert_eq!(
            parse_marker(&upper, NumberStyle::UpperAlpha),
            Ok(n),
            "upper roundtrip failed for {n} ({upper})"
        );
    }
}

#[test]
fn alpha_overflow_parse_rejected() {
    // u32::MAX is "mwlqkwu", so "mwlqkwv" is u32::MAX + 1.
    for s in ["mwlqkwv", "mwlqkxa", "aaaaaaaa", "zzzzzzzz"] {
        assert_eq!(
            parse_marker(s, NumberStyle::LowerAlpha),
            Err(NumberingError::Overflow),
            "expected Overflow for {s}"
        );
        let upper = s.to_ascii_uppercase();
        assert_eq!(
            parse_marker(&upper, NumberStyle::UpperAlpha),
            Err(NumberingError::Overflow),
            "expected Overflow for {upper}"
        );
    }
}

#[test]
fn case_strictness_enforced() {
    assert_eq!(
        parse_marker("iv", NumberStyle::UpperRoman),
        Err(NumberingError::ParseInvalid)
    );
    assert_eq!(
        parse_marker("Iv", NumberStyle::UpperRoman),
        Err(NumberingError::ParseInvalid)
    );
    assert_eq!(
        parse_marker("IV", NumberStyle::LowerRoman),
        Err(NumberingError::ParseInvalid)
    );
    assert_eq!(
        parse_marker("iV", NumberStyle::LowerRoman),
        Err(NumberingError::ParseInvalid)
    );

    assert_eq!(
        parse_marker("aa", NumberStyle::UpperAlpha),
        Err(NumberingError::ParseInvalid)
    );
    assert_eq!(
        parse_marker("Aa", NumberStyle::UpperAlpha),
        Err(NumberingError::ParseInvalid)
    );
    assert_eq!(
        parse_marker("AA", NumberStyle::LowerAlpha),
        Err(NumberingError::ParseInvalid)
    );
    assert_eq!(
        parse_marker("aA", NumberStyle::LowerAlpha),
        Err(NumberingError::ParseInvalid)
    );
}

#[test]
fn empty_parse_rejected_for_all_styles() {
    let styles = [
        NumberStyle::Decimal,
        NumberStyle::DecimalLeadingZero { width: 3 },
        NumberStyle::LowerRoman,
        NumberStyle::UpperRoman,
        NumberStyle::LowerAlpha,
        NumberStyle::UpperAlpha,
    ];
    for style in styles {
        assert_eq!(parse_marker("", style), Err(NumberingError::ParseEmpty));
    }
}

#[test]
fn invalid_parse_rejected_for_all_styles() {
    for bad in ["+1", "-1", " 1", "1 ", "1a", "1_0", "١"] {
        assert_eq!(
            parse_marker(bad, NumberStyle::Decimal),
            Err(NumberingError::ParseInvalid),
            "decimal bad={bad}"
        );
        assert_eq!(
            parse_marker(bad, NumberStyle::DecimalLeadingZero { width: 3 }),
            Err(NumberingError::ParseInvalid),
            "leading zero bad={bad}"
        );
    }
    for bad in ["I ", " I", "I1", "A", "IV.", "Ⅰ", "IIII!"] {
        assert_eq!(
            parse_marker(bad, NumberStyle::UpperRoman),
            Err(NumberingError::ParseInvalid),
            "upper roman bad={bad}"
        );
    }
    for bad in ["i ", " i", "i1", "a", "iv.", "ⅰ"] {
        assert_eq!(
            parse_marker(bad, NumberStyle::LowerRoman),
            Err(NumberingError::ParseInvalid),
            "lower roman bad={bad}"
        );
    }
    for bad in ["a1", " a", "a ", "a-b", "á", "1"] {
        assert_eq!(
            parse_marker(bad, NumberStyle::LowerAlpha),
            Err(NumberingError::ParseInvalid),
            "lower alpha bad={bad}"
        );
    }
    for bad in ["A1", " A", "A ", "A-B", "Á", "1"] {
        assert_eq!(
            parse_marker(bad, NumberStyle::UpperAlpha),
            Err(NumberingError::ParseInvalid),
            "upper alpha bad={bad}"
        );
    }
}

#[test]
fn invalid_characters_checked_before_overflow() {
    assert_eq!(
        parse_marker("999999999999a", NumberStyle::Decimal),
        Err(NumberingError::ParseInvalid)
    );
    assert_eq!(
        parse_marker("zzzzzzzz!", NumberStyle::LowerAlpha),
        Err(NumberingError::ParseInvalid)
    );
    assert_eq!(
        parse_marker("MMMMMMMMMMMMMMMM!", NumberStyle::UpperRoman),
        Err(NumberingError::ParseInvalid)
    );
}

#[test]
fn format_with_suffix_examples_and_errors() {
    assert_eq!(
        format_with_suffix(1, NumberStyle::Decimal, "(", ")"),
        Ok("(1)".to_string())
    );
    assert_eq!(
        format_with_suffix(4, NumberStyle::UpperRoman, "", "."),
        Ok("IV.".to_string())
    );
    assert_eq!(
        format_with_suffix(27, NumberStyle::LowerAlpha, "[", "] "),
        Ok("[aa] ".to_string())
    );
    assert_eq!(
        format_with_suffix(7, NumberStyle::DecimalLeadingZero { width: 3 }, "#", ""),
        Ok("#007".to_string())
    );
    assert_eq!(
        format_with_suffix(0, NumberStyle::UpperRoman, "(", ")"),
        Err(NumberingError::Zero)
    );
    assert_eq!(
        format_with_suffix(4000, NumberStyle::LowerRoman, "(", ")"),
        Err(NumberingError::RomanOutOfRange(4000))
    );
    assert_eq!(
        format_with_suffix(1, NumberStyle::DecimalLeadingZero { width: 11 }, "(", ")"),
        Err(NumberingError::WidthTooLarge)
    );
}

#[test]
fn outline_label_examples_and_errors() {
    assert_eq!(
        outline_label(&[1, 2, 3], NumberStyle::Decimal, '.'),
        Ok("1.2.3".to_string())
    );
    assert_eq!(
        outline_label(&[5], NumberStyle::UpperRoman, '.'),
        Ok("V".to_string())
    );
    assert_eq!(
        outline_label(&[1, 4, 9], NumberStyle::LowerRoman, '-'),
        Ok("i-iv-ix".to_string())
    );
    assert_eq!(
        outline_label(&[1, 27, 703], NumberStyle::UpperAlpha, '/'),
        Ok("A/AA/AAA".to_string())
    );
    assert_eq!(
        outline_label(
            &[0, 7, 1234],
            NumberStyle::DecimalLeadingZero { width: 3 },
            '.'
        ),
        Ok("000.007.1234".to_string())
    );

    assert_eq!(
        outline_label(&[1, 0, 3], NumberStyle::LowerAlpha, '.'),
        Err(NumberingError::Zero)
    );
    assert_eq!(
        outline_label(&[1, 4000], NumberStyle::UpperRoman, '.'),
        Err(NumberingError::RomanOutOfRange(4000))
    );
    assert_eq!(
        outline_label(&[1], NumberStyle::DecimalLeadingZero { width: 11 }, '.'),
        Err(NumberingError::WidthTooLarge)
    );
}

#[test]
fn outline_label_empty_path_rejected() {
    for style in [
        NumberStyle::Decimal,
        NumberStyle::DecimalLeadingZero { width: 3 },
        NumberStyle::LowerRoman,
        NumberStyle::UpperRoman,
        NumberStyle::LowerAlpha,
        NumberStyle::UpperAlpha,
    ] {
        assert_eq!(
            outline_label(&[], style, '.'),
            Err(NumberingError::ParseEmpty)
        );
    }
}

#[test]
fn numbering_error_display_and_std_error() {
    let errors = [
        NumberingError::Zero,
        NumberingError::RomanOutOfRange(4000),
        NumberingError::ParseEmpty,
        NumberingError::ParseInvalid,
        NumberingError::NonCanonicalRoman,
        NumberingError::Overflow,
        NumberingError::WidthTooLarge,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
        let _: &dyn std::error::Error = &err;
    }
}
