use foundation::f16::{f16_to_f32, f32_to_f16};
use foundation::hash::{adler32, crc32, fnv1a64};
use foundation::json::{
    JsonOptions, JsonValue, parse_json, parse_json_with_options, to_json_canonical,
    to_json_compact, to_json_pretty,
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
