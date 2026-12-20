use std::error::Error;

use agent_api::percent_codec::{
    DecodeError, EncodeSet, decode, decode_bytes, decode_form, encode, is_unreserved,
};

#[test]
fn empty_string_round_trips_across_all_sets_and_decoders() {
    for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
        assert_eq!(encode("", set), "");
    }
    assert_eq!(decode(""), Ok(String::new()));
    assert_eq!(decode_bytes(""), Ok(Vec::new()));
    assert_eq!(decode_form(""), Ok(String::new()));
}

#[test]
fn is_unreserved_matches_rfc_3986_exhaustively() {
    let mut count = 0usize;
    for b in 0u8..=255u8 {
        let expected = b.is_ascii_uppercase()
            || b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || matches!(b, b'-' | b'.' | b'_' | b'~');
        assert_eq!(
            is_unreserved(b),
            expected,
            "unexpected is_unreserved result for byte 0x{b:02X}"
        );
        if expected {
            count += 1;
        }
    }
    // 26 upper + 26 lower + 10 digits + 4 symbols ('-', '.', '_', '~') = 66
    assert_eq!(count, 66);
}

#[test]
fn unreserved_characters_pass_through_unchanged_and_idempotently() {
    let unreserved = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    assert_eq!(unreserved.len(), 66);
    for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
        let once = encode(unreserved, set);
        let twice = encode(&once, set);
        assert_eq!(once, unreserved);
        assert_eq!(twice, unreserved);
        assert_eq!(decode(&once), Ok(unreserved.to_owned()));
    }
}

#[test]
fn space_encodes_to_percent_20_in_every_set() {
    for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
        assert_eq!(encode(" ", set), "%20");
        assert_eq!(encode("hello world", set), "hello%20world");
        assert_eq!(
            encode("  leading and trailing  ", set),
            "%20%20leading%20and%20trailing%20%20"
        );
    }
}

#[test]
fn slash_kept_in_path_and_query_but_encoded_in_component() {
    let sample = "/api/v1/items/42";
    assert_eq!(
        encode(sample, EncodeSet::Component),
        "%2Fapi%2Fv1%2Fitems%2F42"
    );
    assert_eq!(encode(sample, EncodeSet::Path), "/api/v1/items/42");
    assert_eq!(encode(sample, EncodeSet::Query), "/api/v1/items/42");
    assert_eq!(decode("%2Fapi%2Fv1%2Fitems%2F42"), Ok(sample.to_owned()));
}

#[test]
fn query_set_encodes_ampersand_equals_plus_hash_and_keeps_question_mark() {
    let sample = "a=1&b=2+3#frag?next/path:user@host!$'()*,;";
    let encoded = encode(sample, EncodeSet::Query);
    assert_eq!(
        encoded,
        "a%3D1%26b%3D2%2B3%23frag?next/path:user@host!$'()*,;"
    );
    assert_eq!(decode(&encoded), Ok(sample.to_owned()));
}

#[test]
fn reserved_chars_exhaustive_ascii_matrix_per_set() {
    let sub_delims = b"!$&'()*+,;=";
    let path_extra = b":@/";
    let query_excluded = b"&=+#";

    for b in 0u8..=127u8 {
        let buf = [b];
        let s = std::str::from_utf8(&buf).expect("ASCII byte is valid UTF-8");
        let pct = format!("%{b:02X}");

        let keep_component = is_unreserved(b);
        assert_eq!(
            encode(s, EncodeSet::Component),
            if keep_component {
                s.to_owned()
            } else {
                pct.clone()
            },
            "Component mismatch for ASCII 0x{b:02X}"
        );

        let keep_path = is_unreserved(b) || sub_delims.contains(&b) || path_extra.contains(&b);
        assert_eq!(
            encode(s, EncodeSet::Path),
            if keep_path { s.to_owned() } else { pct.clone() },
            "Path mismatch for ASCII 0x{b:02X}"
        );

        let keep_query = (keep_path || b == b'?') && !query_excluded.contains(&b);
        assert_eq!(
            encode(s, EncodeSet::Query),
            if keep_query { s.to_owned() } else { pct },
            "Query mismatch for ASCII 0x{b:02X}"
        );
    }
}

#[test]
fn path_set_keeps_sub_delims_colon_at_slash_and_encodes_other_gen_delims() {
    let kept = "!$&'()*+,;=:@/";
    assert_eq!(encode(kept, EncodeSet::Path), kept);
    assert_eq!(
        encode("?#[]%\"<>\\^`{|}", EncodeSet::Path),
        "%3F%23%5B%5D%25%22%3C%3E%5C%5E%60%7B%7C%7D"
    );
}

#[test]
fn multibyte_utf8_encoding_and_decoding() {
    // 2-byte UTF-8: 'é' (U+00E9 -> C3 A9)
    assert_eq!(encode("é", EncodeSet::Component), "%C3%A9");
    assert_eq!(decode("%C3%A9"), Ok("é".to_owned()));

    // 3-byte UTF-8: '€' (U+20AC -> E2 82 AC)
    assert_eq!(encode("€", EncodeSet::Path), "%E2%82%AC");
    assert_eq!(decode("%E2%82%AC"), Ok("€".to_owned()));

    // 4-byte UTF-8 emoji: '😀' (U+1F600 -> F0 9F 98 80) and '🦀' (U+1F980 -> F0 9F A6 80)
    assert_eq!(encode("😀", EncodeSet::Query), "%F0%9F%98%80");
    assert_eq!(encode("🦀", EncodeSet::Component), "%F0%9F%A6%80");
    assert_eq!(decode("%F0%9F%98%80%F0%9F%A6%80"), Ok("😀🦀".to_owned()));

    let mixed = "café/€50?mood=😀";
    for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
        let enc = encode(mixed, set);
        assert!(enc.is_ascii());
        assert_eq!(decode(&enc), Ok(mixed.to_owned()));
    }
}

#[test]
fn lowercase_and_mixed_case_hex_accepted_on_decode() {
    assert_eq!(decode("%c3%a9"), Ok("é".to_owned()));
    assert_eq!(decode("%C3%a9"), Ok("é".to_owned()));
    assert_eq!(decode("%c3%A9"), Ok("é".to_owned()));
    assert_eq!(decode("%2f%3a%3f%23"), Ok("/:?#".to_owned()));
    assert_eq!(decode("%f0%9f%98%80"), Ok("😀".to_owned()));
    assert_eq!(
        decode_bytes("%aB%Cd%eF%01"),
        Ok(vec![0xAB, 0xCD, 0xEF, 0x01])
    );
}

#[test]
fn encode_emits_only_ascii_and_uppercase_hex_digits() {
    let tricky = "\x00\x0a\x1f !\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~\x7fé€😀";
    for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
        let encoded = encode(tricky, set);
        assert!(encoded.is_ascii(), "encoded output must be ASCII-only");
        let bytes = encoded.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                assert!(i + 2 < bytes.len());
                for &hex_byte in &bytes[i + 1..=i + 2] {
                    assert!(
                        hex_byte.is_ascii_digit() || matches!(hex_byte, b'A'..=b'F'),
                        "expected uppercase hex digit, got 0x{hex_byte:02X}"
                    );
                }
                i += 3;
            } else {
                i += 1;
            }
        }
    }
}

#[test]
fn plus_handling_differs_between_decode_and_decode_form() {
    assert_eq!(decode("a+b+c"), Ok("a+b+c".to_owned()));
    assert_eq!(decode_bytes("a+b+c"), Ok(b"a+b+c".to_vec()));
    assert_eq!(decode_form("a+b+c"), Ok("a b c".to_owned()));

    // %2B / %2b must decode to a literal '+' even in decode_form.
    assert_eq!(decode("1+1%3D2%2B0"), Ok("1+1=2+0".to_owned()));
    assert_eq!(decode_form("1+1%3D2%2B0"), Ok("1 1=2+0".to_owned()));
    assert_eq!(decode_form("%2b+%2B"), Ok("+ +".to_owned()));
}

#[test]
fn truncated_escape_errors_report_exact_percent_byte_offset() {
    assert_eq!(decode("%"), Err(DecodeError::TruncatedEscape { offset: 0 }));
    assert_eq!(
        decode("%2"),
        Err(DecodeError::TruncatedEscape { offset: 0 })
    );
    assert_eq!(
        decode("%z"),
        Err(DecodeError::TruncatedEscape { offset: 0 })
    );
    assert_eq!(
        decode("abc%"),
        Err(DecodeError::TruncatedEscape { offset: 3 })
    );
    assert_eq!(
        decode("abc%F"),
        Err(DecodeError::TruncatedEscape { offset: 3 })
    );
    assert_eq!(
        decode("%20%2"),
        Err(DecodeError::TruncatedEscape { offset: 3 })
    );
    // 'é' is 2 bytes in UTF-8, so '%' is at byte offset 2.
    assert_eq!(
        decode("é%"),
        Err(DecodeError::TruncatedEscape { offset: 2 })
    );
    assert_eq!(
        decode("é%a"),
        Err(DecodeError::TruncatedEscape { offset: 2 })
    );
    assert_eq!(
        decode_bytes("hello%1"),
        Err(DecodeError::TruncatedEscape { offset: 5 })
    );
}

#[test]
fn invalid_hex_errors_report_exact_percent_byte_offset() {
    assert_eq!(decode("%GG"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%2G"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%G2"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%-1"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%+1"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("% 0"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%0 "), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%%20"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(
        decode("ok%20bad%XYtail"),
        Err(DecodeError::InvalidHex { offset: 8 })
    );
    // '€' is 3 bytes in UTF-8, so '%' is at byte offset 3.
    assert_eq!(decode("€%zz"), Err(DecodeError::InvalidHex { offset: 3 }));
    assert_eq!(
        decode_bytes("ab%0g"),
        Err(DecodeError::InvalidHex { offset: 2 })
    );
}

#[test]
fn invalid_utf8_errors_report_exact_output_byte_offset() {
    assert_eq!(decode("%FF"), Err(DecodeError::InvalidUtf8 { offset: 0 }));
    assert_eq!(
        decode("abc%FF"),
        Err(DecodeError::InvalidUtf8 { offset: 3 })
    );
    // "%20" decodes to 1 byte (' '), followed by lone leading byte 0xC3 at output offset 1.
    assert_eq!(
        decode("%20%C3"),
        Err(DecodeError::InvalidUtf8 { offset: 1 })
    );
    // "é" is 2 output bytes (0xC3, 0xA9); stray continuation byte 0x80 is at output offset 2.
    assert_eq!(decode("é%80"), Err(DecodeError::InvalidUtf8 { offset: 2 }));
    // UTF-16 surrogate U+D800 (ED A0 80) is invalid UTF-8 starting at output offset 0.
    assert_eq!(
        decode("%ED%A0%80"),
        Err(DecodeError::InvalidUtf8 { offset: 0 })
    );
    // Overlong encoding of '/' (C0 AF) after 'a' is invalid UTF-8 at output offset 1.
    assert_eq!(
        decode("a%C0%AF"),
        Err(DecodeError::InvalidUtf8 { offset: 1 })
    );
    // decode_form converts '+' to ' ' (1 byte), so %FF is at output offset 3.
    assert_eq!(
        decode_form("a+b%FF"),
        Err(DecodeError::InvalidUtf8 { offset: 3 })
    );
}

#[test]
fn percent_followed_by_multibyte_chars_never_panics_and_fails_closed() {
    // Only 1 following char (even though it is 2, 3, or 4 UTF-8 bytes) -> TruncatedEscape.
    assert_eq!(
        decode("%é"),
        Err(DecodeError::TruncatedEscape { offset: 0 })
    );
    assert_eq!(
        decode("%€"),
        Err(DecodeError::TruncatedEscape { offset: 0 })
    );
    assert_eq!(
        decode("%😀"),
        Err(DecodeError::TruncatedEscape { offset: 0 })
    );
    assert_eq!(
        decode("prefix%€"),
        Err(DecodeError::TruncatedEscape { offset: 6 })
    );

    // 2 following chars where at least one is multibyte -> InvalidHex.
    assert_eq!(decode("%éa"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%aé"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%éé"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%€0"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%0€"), Err(DecodeError::InvalidHex { offset: 0 }));
    assert_eq!(decode("%😀a"), Err(DecodeError::InvalidHex { offset: 0 }));
    // 'é' is 2 bytes, so '%' is at byte offset 2.
    assert_eq!(decode("é%😀x"), Err(DecodeError::InvalidHex { offset: 2 }));
    assert_eq!(
        decode_form("a+%1😀"),
        Err(DecodeError::InvalidHex { offset: 2 })
    );
}

#[test]
fn decode_bytes_accepts_all_256_raw_byte_values() {
    let mut upper_encoded = String::new();
    let mut lower_encoded = String::new();
    let mut expected = Vec::with_capacity(256);
    for b in 0u8..=255u8 {
        upper_encoded.push_str(&format!("%{b:02X}"));
        lower_encoded.push_str(&format!("%{b:02x}"));
        expected.push(b);
    }
    assert_eq!(decode_bytes(&upper_encoded), Ok(expected.clone()));
    assert_eq!(decode_bytes(&lower_encoded), Ok(expected));
}

#[test]
fn control_characters_and_nul_byte_round_trip() {
    let mut controls = String::new();
    for b in 0u8..=0x1Fu8 {
        controls.push(b as char);
    }
    controls.push(0x7F as char);

    for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
        let encoded = encode(&controls, set);
        assert_eq!(encoded.len(), controls.len() * 3);
        assert!(encoded.starts_with("%00%01"));
        assert!(encoded.ends_with("%7F"));
        assert_eq!(decode(&encoded), Ok(controls.clone()));
    }
}

#[test]
fn literal_non_ascii_utf8_passes_through_decoders() {
    assert_eq!(decode("café%20latte"), Ok("café latte".to_owned()));
    assert_eq!(decode_form("café+latte%21"), Ok("café latte!".to_owned()));
    assert_eq!(decode_bytes("é%20€"), Ok("é €".as_bytes().to_vec()));
}

#[test]
fn percent_sign_encodes_and_double_encoding_is_exact() {
    for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
        let once = encode("%20", set);
        assert_eq!(once, "%2520");
        assert_eq!(decode(&once), Ok("%20".to_owned()));
        let twice = encode(&once, set);
        assert_eq!(twice, "%252520");
        assert_eq!(decode(&twice), Ok("%2520".to_owned()));
    }
}

#[test]
fn decode_form_reports_truncated_and_invalid_hex_errors_with_offsets() {
    assert_eq!(
        decode_form("key=a+b%"),
        Err(DecodeError::TruncatedEscape { offset: 7 })
    );
    assert_eq!(
        decode_form("key=a+b%1"),
        Err(DecodeError::TruncatedEscape { offset: 7 })
    );
    assert_eq!(
        decode_form("key=a+b%ZZ"),
        Err(DecodeError::InvalidHex { offset: 7 })
    );
}

#[test]
fn lcg_corpus_200_strings_round_trip_across_all_sets() {
    // Deterministic LCG (Knuth / Numerical Recipes 64-bit multiplier).
    let mut state: u64 = 0x5EED_CAFE_1234_5678;
    let mut next_u64 = || -> u64 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state
    };

    let unicode_pool: &[char] = &[
        'é', 'ñ', 'ü', 'ß', 'Ω', 'Ж', '€', '中', '日', '한', '😀', '🦀', '🚀', '𝄞',
    ];

    for case_idx in 0..200usize {
        let len = (next_u64() % 48) as usize;
        let mut s = String::with_capacity(len * 2);
        for _ in 0..len {
            let bucket = next_u64() % 10;
            if bucket < 7 {
                // Full ASCII range 0x00..=0x7F including controls, %, +, reserved, unreserved.
                let b = (next_u64() % 128) as u8;
                s.push(b as char);
            } else {
                let idx = (next_u64() as usize) % unicode_pool.len();
                s.push(unicode_pool[idx]);
            }
        }

        for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
            let encoded = encode(&s, set);
            assert!(
                encoded.is_ascii(),
                "case {case_idx} ({set:?}) produced non-ASCII output"
            );
            let decoded = decode(&encoded)
                .unwrap_or_else(|e| panic!("case {case_idx} ({set:?}) failed decode: {e}"));
            assert_eq!(
                decoded, s,
                "round-trip mismatch on case {case_idx} ({set:?})"
            );
            assert_eq!(
                decode_bytes(&encoded),
                Ok(s.as_bytes().to_vec()),
                "decode_bytes mismatch on case {case_idx} ({set:?})"
            );
        }
    }
}

#[test]
fn deterministic_across_repeated_invocations() {
    let inputs = [
        "",
        "plain_unreserved-123.txt~",
        "/users/alice@example.com:8080/items?a=1&b=2+3#top",
        "café €50 😀 %20 + ?",
    ];
    for input in inputs {
        for set in [EncodeSet::Component, EncodeSet::Path, EncodeSet::Query] {
            let first = encode(input, set);
            for _ in 0..8 {
                assert_eq!(encode(input, set), first);
                assert_eq!(decode(&first), Ok(input.to_owned()));
                assert_eq!(decode_bytes(&first), Ok(input.as_bytes().to_vec()));
            }
        }
    }
    let form_input = "hello+world%21+%C3%A9+%2B";
    let first_form = decode_form(form_input);
    for _ in 0..8 {
        assert_eq!(decode_form(form_input), first_form);
    }
}

#[test]
fn decode_error_implements_display_and_std_error() {
    let errors = [
        DecodeError::TruncatedEscape { offset: 4 },
        DecodeError::InvalidHex { offset: 7 },
        DecodeError::InvalidUtf8 { offset: 12 },
    ];
    for err in errors {
        let dyn_err: &dyn Error = &err;
        let msg = dyn_err.to_string();
        assert!(!msg.is_empty());
        assert!(dyn_err.source().is_none());
    }
    assert!(
        DecodeError::TruncatedEscape { offset: 4 }
            .to_string()
            .contains('4')
    );
    assert!(
        DecodeError::InvalidHex { offset: 7 }
            .to_string()
            .contains('7')
    );
    assert!(
        DecodeError::InvalidUtf8 { offset: 12 }
            .to_string()
            .contains("12")
    );
}
