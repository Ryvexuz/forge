use foundation::f16::{f16_to_f32, f32_to_f16};
use foundation::hash::{
    FNV1A64_OFFSET, FNV1A64_PRIME, Fnv1a64Hasher, adler32, crc32, fnv1a64, fnv1a64_update,
};
use foundation::json::{
    JsonOptions, JsonValue, escape_json_string, parse_json, parse_json_with_options,
    to_json_canonical, to_json_compact, to_json_pretty, write_escaped_str,
    write_escaped_str_contents,
};
use foundation::sha256::{Sha256Hasher, sha256_hex, sha256_reader};
use std::io::Cursor;

#[test]
fn sha256_nist_vectors_and_streaming() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );

    let mut h = Sha256Hasher::new();
    h.update(b"ab");
    h.update(b"c");
    assert_eq!(
        h.finalize_hex(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let payload = vec![0x5A_u8; 100_000];
    let mut cursor = Cursor::new(&payload);
    let (n, hex) = sha256_reader(&mut cursor).unwrap();
    assert_eq!(n, 100_000);
    assert_eq!(hex, sha256_hex(&payload));
}

#[test]
fn crc32_adler32_and_fnv1a64_standard_vectors() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0x0000_0000);
    assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    assert_eq!(adler32(b""), 0x0000_0001);
    assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
}

#[test]
fn f16_roundtrip_and_special_values() {
    assert_eq!(f16_to_f32(0x3C00), 1.0);
    assert_eq!(f16_to_f32(0xC000), -2.0);
    assert_eq!(f16_to_f32(0x0000), 0.0);
    assert_eq!(f16_to_f32(0x7C00), f32::INFINITY);
    assert_eq!(f16_to_f32(0xFC00), f32::NEG_INFINITY);
    assert!(f16_to_f32(0x7E00).is_nan());
    // Smallest positive subnormal 2^-24
    assert_eq!(f16_to_f32(0x0001), 2.0_f32.powi(-24));

    for bits in 0_u16..=0xFFFF {
        let f = f16_to_f32(bits);
        if f.is_finite() {
            let rt = f32_to_f16(f);
            if f == 0.0 {
                assert_eq!(rt & 0x7FFF, 0);
            } else {
                assert_eq!(rt, bits, "mismatch for bits 0x{bits:04x}");
            }
        }
    }
}

#[test]
fn json_roundtrip_surrogates_and_strict_limits() {
    let parsed = parse_json(r#"{"b":[1,2.5,true,null,"\uD83D\uDE00"],"a":"hi\n"}"#).unwrap();
    let canon = to_json_canonical(&parsed).unwrap();
    assert_eq!(canon, r#"{"a":"hi\n","b":[1,2.5,true,null,"😀"]}"#);
    assert_eq!(parse_json(&canon).unwrap(), parsed);
    assert!(to_json_pretty(&parsed).unwrap().contains('\n'));
    assert_eq!(to_json_compact(&JsonValue::Float(2.0)).unwrap(), "2");

    // Strict mode rejects duplicate keys, byte limit, and depth limit.
    let err = parse_json_with_options(r#"{"a":1,"a":2}"#, JsonOptions::strict(1024, 16)).unwrap_err();
    assert!(err.0.contains("duplicate"), "err={err}");
    assert!(parse_json_with_options("{}", JsonOptions::strict(1, 16)).is_err());
    assert!(parse_json_with_options("[[1]]", JsonOptions::strict(1024, 1)).is_err());
    assert!(parse_json("01").is_err());
    assert!(parse_json(r#""\uDC00""#).is_err());
}

/// Byte-at-a-time FNV-1a 64 written from the published algorithm, independent of `foundation`.
fn reference_fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

#[test]
fn fnv1a64_published_vectors_and_constants() {
    assert_eq!(FNV1A64_OFFSET, 0xcbf2_9ce4_8422_2325);
    assert_eq!(FNV1A64_PRIME, 0x100_0000_01b3);
    // Vectors from the FNV reference test suite (Noll, `test_fnv.c`).
    assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
}

#[test]
fn fnv1a64_streaming_matches_one_shot_for_every_split() {
    let data: Vec<u8> = (0..=255_u8).chain((0..64).map(|i| i * 3)).collect();
    let whole = fnv1a64(&data);
    assert_eq!(whole, reference_fnv1a64(&data));
    for split in 0..=data.len() {
        let (a, b) = data.split_at(split);
        let mut h = Fnv1a64Hasher::new();
        h.update(a);
        h.update(b);
        assert_eq!(h.finish(), whole, "split at {split}");
        assert_eq!(fnv1a64_update(fnv1a64_update(FNV1A64_OFFSET, a), b), whole);
    }
    let mut bytewise = Fnv1a64Hasher::default();
    for &b in &data {
        bytewise.update(&[b]);
    }
    assert_eq!(bytewise.finish(), whole);
    assert_eq!(Fnv1a64Hasher::new().finish(), FNV1A64_OFFSET);
    assert_eq!(fnv1a64_update(0x1234, &[]), 0x1234);
}

#[test]
fn escape_json_string_controls_quotes_and_unicode() {
    assert_eq!(escape_json_string(""), "");
    assert_eq!(escape_json_string("plain ASCII"), "plain ASCII");
    assert_eq!(escape_json_string("a\"b\\c"), "a\\\"b\\\\c");
    assert_eq!(escape_json_string("\u{8}\u{c}\n\r\t"), "\\b\\f\\n\\r\\t");
    assert_eq!(
        escape_json_string("\u{0}\u{1}\u{1b}\u{1f}"),
        "\\u0000\\u0001\\u001b\\u001f"
    );
    // U+0020 and above, DEL, non-ASCII and astral characters pass through unchanged.
    assert_eq!(escape_json_string(" \u{7f}é漢🦀/"), " \u{7f}é漢🦀/");

    // Every code point below U+0080 matches `write_escaped_str` minus its quotes and
    // round-trips through the parser.
    for cp in 0_u32..0x80 {
        let s = format!("x{}y", char::from_u32(cp).unwrap());
        let mut quoted = String::new();
        write_escaped_str(&s, &mut quoted);
        let body = escape_json_string(&s);
        assert_eq!(quoted, format!("\"{body}\""), "U+{cp:04X}");
        let mut contents = String::from("prefix:");
        write_escaped_str_contents(&s, &mut contents);
        assert_eq!(contents, format!("prefix:{body}"));
        assert_eq!(
            parse_json(&quoted).unwrap(),
            JsonValue::String(s),
            "U+{cp:04X}"
        );
    }
}
