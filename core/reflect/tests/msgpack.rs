use reflect::msgpack::{
    DecodeLimits, MpError, MpValue, decode, decode_prefix, decode_prefix_with_limits,
    decode_with_limits, encode, try_encode,
};

/// Asserts `v` encodes to exactly `expected` and decodes back to `v.normalized()`.
fn golden(v: &MpValue, expected: &[u8]) {
    let bytes = encode(v);
    assert_eq!(bytes, expected, "encoding of {v:?}");
    assert_eq!(decode(&bytes), Ok(v.normalized()), "decoding of {v:?}");
}

/// Asserts `v` encodes with header `head` followed by a payload of `payload_len` bytes,
/// and that it roundtrips.
fn golden_header(v: &MpValue, head: &[u8], payload_len: usize) {
    let bytes = encode(v);
    assert_eq!(&bytes[..head.len()], head, "header of {v:?}");
    assert_eq!(bytes.len(), head.len() + payload_len, "length of {v:?}");
    assert_eq!(decode(&bytes), Ok(v.normalized()));
}

/// Deterministic 64-bit LCG (Knuth MMIX constants) for reproducible cross-platform sweeps.
struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn byte(&mut self) -> u8 {
        self.next_u64().to_be_bytes()[0]
    }

    fn below(&mut self, n: u64) -> usize {
        usize::try_from((self.next_u64() >> 33) % n).unwrap()
    }
}

fn composite() -> MpValue {
    MpValue::Map(vec![
        (MpValue::Str("name".into()), MpValue::Str("forge".into())),
        (
            MpValue::Str("ints".into()),
            MpValue::Array(vec![
                MpValue::UInt(0),
                MpValue::UInt(300),
                MpValue::Int(-1),
                MpValue::Int(-40_000),
                MpValue::UInt(u64::MAX),
                MpValue::Int(i64::MIN),
            ]),
        ),
        (MpValue::UInt(7), MpValue::F64(-0.0)),
        (MpValue::Nil, MpValue::Bool(true)),
        (MpValue::Bin(vec![1, 2, 3]), MpValue::F32(1.5)),
        (
            MpValue::Ext(-1, vec![0; 8]),
            MpValue::Array(vec![MpValue::Map(vec![]), MpValue::Array(vec![])]),
        ),
        (MpValue::Str("x".repeat(40)), MpValue::Ext(5, vec![9; 3])),
    ])
}

#[test]
fn nil_and_bool_golden() {
    golden(&MpValue::Nil, &[0xc0]);
    golden(&MpValue::Bool(false), &[0xc2]);
    golden(&MpValue::Bool(true), &[0xc3]);
}

#[test]
fn unsigned_format_boundaries() {
    golden(&MpValue::UInt(0), &[0x00]);
    golden(&MpValue::UInt(127), &[0x7f]);
    golden(&MpValue::UInt(128), &[0xcc, 0x80]);
    golden(&MpValue::UInt(255), &[0xcc, 0xff]);
    golden(&MpValue::UInt(256), &[0xcd, 0x01, 0x00]);
    golden(&MpValue::UInt(65_535), &[0xcd, 0xff, 0xff]);
    golden(&MpValue::UInt(65_536), &[0xce, 0x00, 0x01, 0x00, 0x00]);
    golden(
        &MpValue::UInt(u64::from(u32::MAX)),
        &[0xce, 0xff, 0xff, 0xff, 0xff],
    );
    golden(
        &MpValue::UInt(u64::from(u32::MAX) + 1),
        &[0xcf, 0, 0, 0, 1, 0, 0, 0, 0],
    );
    golden(
        &MpValue::UInt(u64::MAX),
        &[0xcf, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
    );
}

#[test]
fn signed_format_boundaries() {
    golden(&MpValue::Int(-1), &[0xff]);
    golden(&MpValue::Int(-32), &[0xe0]);
    golden(&MpValue::Int(-33), &[0xd0, 0xdf]);
    golden(&MpValue::Int(-128), &[0xd0, 0x80]);
    golden(&MpValue::Int(-129), &[0xd1, 0xff, 0x7f]);
    golden(&MpValue::Int(-32_768), &[0xd1, 0x80, 0x00]);
    golden(&MpValue::Int(-32_769), &[0xd2, 0xff, 0xff, 0x7f, 0xff]);
    golden(&MpValue::Int(i64::from(i32::MIN)), &[0xd2, 0x80, 0, 0, 0]);
    golden(
        &MpValue::Int(i64::from(i32::MIN) - 1),
        &[0xd3, 0xff, 0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff],
    );
    golden(&MpValue::Int(i64::MIN), &[0xd3, 0x80, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn non_negative_int_normalises_to_uint() {
    // Non-negative Int uses the unsigned family and decodes as UInt.
    golden(&MpValue::Int(0), &[0x00]);
    golden(&MpValue::Int(127), &[0x7f]);
    golden(&MpValue::Int(128), &[0xcc, 0x80]);
    golden(
        &MpValue::Int(i64::MAX),
        &[0xcf, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
    );
    assert_eq!(decode(&encode(&MpValue::Int(5))), Ok(MpValue::UInt(5)));
    assert_ne!(MpValue::Int(5), MpValue::UInt(5));
    assert_eq!(MpValue::Int(5).normalized(), MpValue::UInt(5));
    assert_eq!(MpValue::Int(-5).normalized(), MpValue::Int(-5));
    // Non-canonical signed formats holding non-negative values decode normalised too.
    assert_eq!(decode(&[0xd0, 0x05]), Ok(MpValue::UInt(5)));
    assert_eq!(decode(&[0xd1, 0x00, 0x05]), Ok(MpValue::UInt(5)));
    assert_eq!(
        decode(&[0xd3, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
        Ok(MpValue::UInt(u64::try_from(i64::MAX).unwrap()))
    );
    // Non-canonical wide unsigned formats are accepted.
    assert_eq!(
        decode(&[0xcf, 0, 0, 0, 0, 0, 0, 0, 1]),
        Ok(MpValue::UInt(1))
    );
    // normalized recurses into containers.
    let nested = MpValue::Map(vec![(
        MpValue::Int(1),
        MpValue::Array(vec![MpValue::Int(2), MpValue::Int(-2)]),
    )]);
    let expected = MpValue::Map(vec![(
        MpValue::UInt(1),
        MpValue::Array(vec![MpValue::UInt(2), MpValue::Int(-2)]),
    )]);
    assert_eq!(nested.normalized(), expected);
    assert_eq!(decode(&encode(&nested)), Ok(expected));
}

#[test]
fn fixstr_and_str8_boundary() {
    let s31 = "a".repeat(31);
    let mut expected = vec![0xbf];
    expected.extend_from_slice(s31.as_bytes());
    golden(&MpValue::Str(s31), &expected);

    let s32 = "b".repeat(32);
    let mut expected = vec![0xd9, 32];
    expected.extend_from_slice(s32.as_bytes());
    golden(&MpValue::Str(s32), &expected);

    golden(&MpValue::Str(String::new()), &[0xa0]);
    golden(&MpValue::Str("é".into()), &[0xa2, 0xc3, 0xa9]);
}

#[test]
fn str16_and_str32_boundaries() {
    golden_header(&MpValue::Str("c".repeat(255)), &[0xd9, 0xff], 255);
    golden_header(&MpValue::Str("c".repeat(256)), &[0xda, 0x01, 0x00], 256);
    golden_header(
        &MpValue::Str("c".repeat(65_535)),
        &[0xda, 0xff, 0xff],
        65_535,
    );
    golden_header(
        &MpValue::Str("c".repeat(65_536)),
        &[0xdb, 0x00, 0x01, 0x00, 0x00],
        65_536,
    );
}

#[test]
fn bin8_bin16_bin32_boundaries() {
    golden(&MpValue::Bin(vec![]), &[0xc4, 0x00]);
    golden(&MpValue::Bin(vec![0xab]), &[0xc4, 0x01, 0xab]);
    golden_header(&MpValue::Bin(vec![7; 255]), &[0xc4, 0xff], 255);
    golden_header(&MpValue::Bin(vec![7; 256]), &[0xc5, 0x01, 0x00], 256);
    golden_header(&MpValue::Bin(vec![7; 65_535]), &[0xc5, 0xff, 0xff], 65_535);
    golden_header(&MpValue::Bin(vec![7; 65_536]), &[0xc6, 0, 1, 0, 0], 65_536);
}

#[test]
fn fixarray_and_array16_boundaries() {
    golden(&MpValue::Array(vec![]), &[0x90]);
    let a15 = MpValue::Array(vec![MpValue::Nil; 15]);
    let mut expected = vec![0x9f];
    expected.extend_from_slice(&[0xc0; 15]);
    golden(&a15, &expected);

    let a16 = MpValue::Array(vec![MpValue::Nil; 16]);
    let mut expected = vec![0xdc, 0x00, 0x10];
    expected.extend_from_slice(&[0xc0; 16]);
    golden(&a16, &expected);

    golden_header(
        &MpValue::Array(vec![MpValue::Nil; 65_535]),
        &[0xdc, 0xff, 0xff],
        65_535,
    );
    golden_header(
        &MpValue::Array(vec![MpValue::Nil; 65_536]),
        &[0xdd, 0, 1, 0, 0],
        65_536,
    );
}

#[test]
fn fixmap_and_map16_boundaries() {
    golden(&MpValue::Map(vec![]), &[0x80]);
    let entries = |n: u64| -> Vec<(MpValue, MpValue)> {
        (0..n).map(|i| (MpValue::UInt(i), MpValue::Nil)).collect()
    };
    let mut expected = vec![0x8f];
    for i in 0..15u8 {
        expected.extend_from_slice(&[i, 0xc0]);
    }
    golden(&MpValue::Map(entries(15)), &expected);

    let mut expected = vec![0xde, 0x00, 0x10];
    for i in 0..16u8 {
        expected.extend_from_slice(&[i, 0xc0]);
    }
    golden(&MpValue::Map(entries(16)), &expected);

    let big = encode(&MpValue::Map(entries(65_536)));
    assert_eq!(&big[..5], &[0xdf, 0, 1, 0, 0]);
    assert_eq!(decode(&big), Ok(MpValue::Map(entries(65_536))));
}

#[test]
fn fixext_sizes_and_ext8() {
    golden(&MpValue::Ext(1, vec![0xaa]), &[0xd4, 0x01, 0xaa]);
    golden(&MpValue::Ext(2, vec![1, 2]), &[0xd5, 0x02, 1, 2]);
    golden(
        &MpValue::Ext(-1, vec![1, 2, 3, 4]),
        &[0xd6, 0xff, 1, 2, 3, 4],
    );
    golden_header(&MpValue::Ext(-128, vec![0; 8]), &[0xd7, 0x80], 8);
    golden_header(&MpValue::Ext(127, vec![0; 16]), &[0xd8, 0x7f], 16);
    // Sizes without a fixext form use ext8/16/32: header, length, then type.
    golden(&MpValue::Ext(3, vec![]), &[0xc7, 0x00, 0x03]);
    golden(
        &MpValue::Ext(3, vec![9, 9, 9]),
        &[0xc7, 0x03, 0x03, 9, 9, 9],
    );
    golden_header(&MpValue::Ext(4, vec![0; 17]), &[0xc7, 17, 0x04], 17);
    golden_header(&MpValue::Ext(4, vec![0; 255]), &[0xc7, 0xff, 0x04], 255);
    golden_header(
        &MpValue::Ext(4, vec![0; 256]),
        &[0xc8, 0x01, 0x00, 0x04],
        256,
    );
    golden_header(
        &MpValue::Ext(4, vec![0; 65_536]),
        &[0xc9, 0, 1, 0, 0, 0x04],
        65_536,
    );
}

#[test]
fn floats_bit_exact() {
    golden(&MpValue::F32(1.5), &[0xca, 0x3f, 0xc0, 0x00, 0x00]);
    golden(&MpValue::F64(1.5), &[0xcb, 0x3f, 0xf8, 0, 0, 0, 0, 0, 0]);
    golden(&MpValue::F32(-0.0), &[0xca, 0x80, 0, 0, 0]);
    golden(&MpValue::F64(-0.0), &[0xcb, 0x80, 0, 0, 0, 0, 0, 0, 0]);
    // Floats keep their width even when the value is integral.
    golden(&MpValue::F64(1.0), &[0xcb, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0]);

    let f32_bits = [
        0x7fc0_0001_u32,
        0xffc1_2345,
        0x7f80_0001,
        0x7f80_0000,
        0x0000_0001,
    ];
    for bits in f32_bits {
        let back = decode(&encode(&MpValue::F32(f32::from_bits(bits)))).unwrap();
        match back {
            MpValue::F32(f) => assert_eq!(f.to_bits(), bits),
            other => panic!("expected F32, got {other:?}"),
        }
    }
    let f64_bits = [
        0x7ff8_0000_dead_beef_u64,
        0xfff0_0000_0000_0001,
        0x7ff0_0000_0000_0000,
        0x8000_0000_0000_0000,
        0x0000_0000_0000_0001,
    ];
    for bits in f64_bits {
        let back = decode(&encode(&MpValue::F64(f64::from_bits(bits)))).unwrap();
        match back {
            MpValue::F64(f) => assert_eq!(f.to_bits(), bits),
            other => panic!("expected F64, got {other:?}"),
        }
    }
    // Equality is bitwise: NaN equals itself, -0.0 differs from 0.0, widths are distinct.
    assert_eq!(MpValue::F64(f64::NAN), MpValue::F64(f64::NAN));
    assert_ne!(MpValue::F64(0.0), MpValue::F64(-0.0));
    assert_ne!(MpValue::F32(1.0), MpValue::F64(1.0));
}

#[test]
fn nested_roundtrip() {
    let v = composite();
    let bytes = encode(&v);
    assert_eq!(decode(&bytes), Ok(v.clone()));
    assert_eq!(encode(&decode(&bytes).unwrap()), bytes);

    let mut deep = MpValue::Str("leaf".into());
    for i in 0..50 {
        deep = if i % 2 == 0 {
            MpValue::Array(vec![deep, MpValue::Int(-i - 1)])
        } else {
            MpValue::Map(vec![(MpValue::UInt(u64::try_from(i).unwrap()), deep)])
        };
    }
    assert_eq!(decode(&encode(&deep)), Ok(deep));
}

#[test]
fn map_order_preserved() {
    let keys = ["zeta", "alpha", "mid", "alpha", "0"];
    let v = MpValue::Map(
        keys.iter()
            .enumerate()
            .map(|(i, k)| {
                (
                    MpValue::Str((*k).into()),
                    MpValue::UInt(u64::try_from(i).unwrap()),
                )
            })
            .collect(),
    );
    let bytes = encode(&v);
    // First key on the wire is "zeta", proving no reordering.
    assert_eq!(&bytes[..6], &[0x85, 0xa4, b'z', b'e', b't', b'a']);
    let MpValue::Map(entries) = decode(&bytes).unwrap() else {
        panic!("expected map");
    };
    let got: Vec<&str> = entries
        .iter()
        .map(|(k, _)| match k {
            MpValue::Str(s) => s.as_str(),
            _ => panic!("expected str key"),
        })
        .collect();
    assert_eq!(got, keys);
}

#[test]
fn reserved_byte_rejected() {
    assert_eq!(decode(&[0xc1]), Err(MpError::ReservedByte { pos: 0 }));
    assert_eq!(
        decode(&[0x93, 0x01, 0x02, 0xc1]),
        Err(MpError::ReservedByte { pos: 3 })
    );
    assert_eq!(
        decode(&[0x81, 0xc1, 0x00]),
        Err(MpError::ReservedByte { pos: 1 })
    );
}

#[test]
fn truncated_headers_report_position() {
    assert_eq!(decode(&[]), Err(MpError::UnexpectedEof { pos: 0 }));
    assert_eq!(
        decode(&[0xcd, 0x01]),
        Err(MpError::UnexpectedEof { pos: 1 })
    );
    assert_eq!(
        decode(&[0xcb, 0, 0, 0]),
        Err(MpError::UnexpectedEof { pos: 1 })
    );
    assert_eq!(decode(&[0xd9]), Err(MpError::UnexpectedEof { pos: 1 }));
    assert_eq!(
        decode(&[0xd9, 3, b'a']),
        Err(MpError::UnexpectedEof { pos: 2 })
    );
    assert_eq!(decode(&[0xd4]), Err(MpError::UnexpectedEof { pos: 1 }));
    assert_eq!(
        decode(&[0xd4, 0x01]),
        Err(MpError::UnexpectedEof { pos: 2 })
    );
    assert_eq!(
        decode(&[0x92, 0x01]),
        Err(MpError::UnexpectedEof { pos: 1 })
    );
    assert_eq!(
        decode(&[0x91, 0x92, 0x00]),
        Err(MpError::UnexpectedEof { pos: 2 })
    );
}

#[test]
fn truncation_at_every_prefix_is_eof() {
    let bytes = encode(&composite());
    assert!(bytes.len() > 80);
    for cut in 0..bytes.len() {
        match decode(&bytes[..cut]) {
            Err(MpError::UnexpectedEof { pos }) => assert!(pos <= cut, "cut {cut} pos {pos}"),
            other => panic!("prefix of length {cut} gave {other:?}"),
        }
        assert!(matches!(
            decode_prefix(&bytes[..cut]),
            Err(MpError::UnexpectedEof { .. })
        ));
    }
    assert_eq!(decode(&bytes), Ok(composite()));
}

#[test]
fn length_bomb_rejected_before_allocation() {
    // Declared lengths beyond the 64 MiB default limit.
    assert_eq!(
        decode(&[0xdb, 0xff, 0xff, 0xff, 0xff]),
        Err(MpError::LengthTooLarge)
    );
    assert_eq!(
        decode(&[0xc6, 0xff, 0xff, 0xff, 0xff]),
        Err(MpError::LengthTooLarge)
    );
    assert_eq!(
        decode(&[0xc9, 0xff, 0xff, 0xff, 0xff, 0x01]),
        Err(MpError::LengthTooLarge)
    );
    assert_eq!(
        decode(&[0xdd, 0xff, 0xff, 0xff, 0xff]),
        Err(MpError::LengthTooLarge)
    );
    assert_eq!(
        decode(&[0xdf, 0xff, 0xff, 0xff, 0xff]),
        Err(MpError::LengthTooLarge)
    );
    // Within the limit but longer than the remaining input: rejected as EOF at the payload.
    assert_eq!(
        decode(&[0xc6, 0x01, 0x00, 0x00, 0x00, 0xaa]),
        Err(MpError::UnexpectedEof { pos: 5 })
    );
    assert_eq!(
        decode(&[0xdd, 0x03, 0x00, 0x00, 0x00, 0xc0]),
        Err(MpError::UnexpectedEof { pos: 5 })
    );
    // A map of n entries needs at least 2n bytes.
    assert_eq!(
        decode(&[0x82, 0x00, 0x00, 0x00]),
        Err(MpError::UnexpectedEof { pos: 1 })
    );
    // Custom max_len applies to payloads and element counts.
    let limits = DecodeLimits {
        max_depth: 8,
        max_len: 3,
    };
    assert_eq!(
        decode_with_limits(&[0xa3, b'a', b'b', b'c'], limits),
        Ok(MpValue::Str("abc".into()))
    );
    assert_eq!(
        decode_with_limits(&[0xa4, b'a', b'b', b'c', b'd'], limits),
        Err(MpError::LengthTooLarge)
    );
    assert_eq!(
        decode_with_limits(&[0x94, 0, 0, 0, 0], limits),
        Err(MpError::LengthTooLarge)
    );
    assert_eq!(
        decode_with_limits(
            &[0xd8, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            limits
        ),
        Err(MpError::LengthTooLarge)
    );
}

#[test]
fn depth_limit_enforced() {
    let nest = |n: usize| {
        let mut bytes = vec![0x91; n];
        bytes.push(0xc0);
        bytes
    };
    assert_eq!(
        DecodeLimits::default(),
        DecodeLimits {
            max_depth: 128,
            max_len: 64 * 1024 * 1024
        }
    );
    assert!(decode(&nest(128)).is_ok());
    assert_eq!(decode(&nest(129)), Err(MpError::DepthExceeded));
    assert_eq!(decode(&nest(100_000)), Err(MpError::DepthExceeded));
    // Maps count as nesting levels too.
    let mut maps = vec![0x81, 0x00, 0x81, 0x00];
    maps.push(0xc0);
    let limits = DecodeLimits {
        max_depth: 1,
        ..DecodeLimits::DEFAULT
    };
    assert_eq!(
        decode_with_limits(&maps, limits),
        Err(MpError::DepthExceeded)
    );
    assert_eq!(
        decode_with_limits(&[0x81, 0x00, 0xc0], limits),
        Ok(MpValue::Map(vec![(MpValue::UInt(0), MpValue::Nil)]))
    );
    // Depth 0 still admits scalars but no containers.
    let zero = DecodeLimits {
        max_depth: 0,
        ..DecodeLimits::DEFAULT
    };
    assert_eq!(decode_with_limits(&[0x05], zero), Ok(MpValue::UInt(5)));
    assert_eq!(
        decode_with_limits(&[0x90], zero),
        Err(MpError::DepthExceeded)
    );
}

#[test]
fn invalid_utf8_rejected() {
    assert_eq!(decode(&[0xa1, 0xff]), Err(MpError::InvalidUtf8 { pos: 1 }));
    assert_eq!(
        decode(&[0xa3, b'o', b'k', 0x80]),
        Err(MpError::InvalidUtf8 { pos: 3 })
    );
    // Truncated multibyte sequence inside the declared payload.
    assert_eq!(
        decode(&[0xd9, 0x02, b'a', 0xc3]),
        Err(MpError::InvalidUtf8 { pos: 3 })
    );
    // The same bytes are fine as bin.
    assert_eq!(decode(&[0xc4, 0x01, 0xff]), Ok(MpValue::Bin(vec![0xff])));
}

#[test]
fn trailing_bytes_rejected() {
    assert_eq!(
        decode(&[0xc0, 0xc0]),
        Err(MpError::TrailingBytes { pos: 1 })
    );
    assert_eq!(
        decode(&[0x92, 1, 2, 0xff, 0xff]),
        Err(MpError::TrailingBytes { pos: 3 })
    );
    // A trailing reserved byte is still a trailing-bytes error: decode never parses past the value.
    assert_eq!(
        decode(&[0x01, 0xc1]),
        Err(MpError::TrailingBytes { pos: 1 })
    );
}

#[test]
fn decode_prefix_reports_consumed() {
    let a = encode(&composite());
    let b = encode(&MpValue::Int(-1000));
    let mut stream = a.clone();
    stream.extend_from_slice(&b);
    stream.push(0xc1);

    let (first, used) = decode_prefix(&stream).unwrap();
    assert_eq!(first, composite());
    assert_eq!(used, a.len());
    let (second, used2) = decode_prefix(&stream[used..]).unwrap();
    assert_eq!(second, MpValue::Int(-1000));
    assert_eq!(used2, b.len());
    assert_eq!(
        decode_prefix(&stream[used + used2..]),
        Err(MpError::ReservedByte { pos: 0 })
    );
    assert_eq!(decode_prefix(&[0x05, 0xff]), Ok((MpValue::UInt(5), 1)));
    assert_eq!(
        decode_prefix_with_limits(
            &[0x91, 0x91, 0xc0, 0x00],
            DecodeLimits {
                max_depth: 2,
                max_len: 1
            }
        ),
        Ok((MpValue::Array(vec![MpValue::Array(vec![MpValue::Nil])]), 3))
    );
}

#[test]
fn errors_display_and_try_encode() {
    assert_eq!(
        MpError::UnexpectedEof { pos: 4 }.to_string(),
        "unexpected end of input at byte 4"
    );
    assert_eq!(
        MpError::ReservedByte { pos: 0 }.to_string(),
        "reserved marker byte 0xc1 at byte 0"
    );
    let err: Box<dyn std::error::Error> = Box::new(MpError::DepthExceeded);
    assert_eq!(err.to_string(), "maximum nesting depth exceeded");
    assert_eq!(try_encode(&composite()), Ok(encode(&composite())));
}

#[test]
fn random_buffers_never_panic() {
    let mut rng = Lcg(0x6d73_6770_6163_6b21);
    let seeds: Vec<Vec<u8>> = vec![
        encode(&composite()),
        encode(&MpValue::Array(vec![MpValue::Str("abc".into()); 20])),
    ];
    let mut decoded_ok = 0usize;
    for iter in 0..10_000 {
        let buf: Vec<u8> = if iter % 2 == 0 {
            let len = rng.below(64);
            (0..len).map(|_| rng.byte()).collect()
        } else {
            // Mutate a valid encoding so the sweep reaches deep decoder paths.
            let mut b = seeds[rng.below(2)].clone();
            for _ in 0..=rng.below(4) {
                let i = rng.below(u64::try_from(b.len()).unwrap());
                b[i] = rng.byte();
            }
            let keep = rng.below(u64::try_from(b.len()).unwrap() + 1);
            b.truncate(keep);
            b
        };
        if let Ok((v, used)) = decode_prefix(&buf) {
            assert!(used <= buf.len());
            // Decoded values are normalised, so re-encoding is canonical and decodes identically.
            let again = encode(&v);
            assert_eq!(decode(&again), Ok(v.clone()));
            assert!(again.len() <= used, "canonical encoding is never longer");
            decoded_ok += 1;
        }
        match decode(&buf) {
            Ok(v) => assert_eq!(decode_prefix(&buf), Ok((v, buf.len()))),
            Err(
                MpError::UnexpectedEof { pos }
                | MpError::InvalidUtf8 { pos }
                | MpError::ReservedByte { pos }
                | MpError::TrailingBytes { pos },
            ) => {
                assert!(pos <= buf.len());
            }
            Err(MpError::DepthExceeded | MpError::LengthTooLarge) => {}
        }
    }
    assert!(
        decoded_ok > 100,
        "sweep should decode a meaningful share of inputs: {decoded_ok}"
    );
}
