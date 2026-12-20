use std::error::Error as _;

use reflect::varint::{
    MAX_ENCODED_LEN_I32, MAX_ENCODED_LEN_I64, MAX_ENCODED_LEN_U32, MAX_ENCODED_LEN_U64,
    VarintError, VarintReadError, VarintReader, decode_i32, decode_i32_lenient, decode_i64,
    decode_i64_lenient, decode_u32, decode_u32_lenient, decode_u64, decode_u64_lenient, encode_i32,
    encode_i64, encode_u32, encode_u64, encoded_len_i32, encoded_len_i64, encoded_len_u32,
    encoded_len_u64, zigzag_decode, zigzag_decode_i32, zigzag_encode, zigzag_encode_i32,
};

/// Deterministic xorshift64* generator for reproducible cross-platform sweeps.
struct XorShift64(u64);

impl XorShift64 {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

#[test]
fn unsigned_known_vectors() {
    let cases: &[(u64, &[u8])] = &[
        (0, &[0x00]),
        (1, &[0x01]),
        (127, &[0x7f]),
        (128, &[0x80, 0x01]),
        (300, &[0xac, 0x02]),
        (16_383, &[0xff, 0x7f]),
        (16_384, &[0x80, 0x80, 0x01]),
        (624_485, &[0xe5, 0x8e, 0x26]),
        (
            1u64 << 63,
            &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01],
        ),
        (
            u64::MAX,
            &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
        ),
    ];

    for &(value, expected) in cases {
        let mut buf = Vec::new();
        let written = encode_u64(value, &mut buf);
        assert_eq!(written, expected.len(), "written len for {value}");
        assert_eq!(
            encoded_len_u64(value),
            expected.len(),
            "encoded_len for {value}"
        );
        assert_eq!(buf.as_slice(), expected, "bytes for {value}");
        assert_eq!(decode_u64(&buf), Ok((value, expected.len())));
        assert_eq!(decode_u64_lenient(&buf), Ok((value, expected.len())));

        // Trailing bytes after the terminating byte must be ignored.
        buf.extend_from_slice(&[0xff, 0xfe, 0x00]);
        assert_eq!(decode_u64(&buf), Ok((value, expected.len())));
    }
}

#[test]
fn signed_known_vectors() {
    let cases: &[(i64, &[u8])] = &[
        (0, &[0x00]),
        (1, &[0x01]),
        (-1, &[0x7f]),
        (63, &[0x3f]),
        (64, &[0xc0, 0x00]),
        (-64, &[0x40]),
        (-65, &[0xbf, 0x7f]),
        (127, &[0xff, 0x00]),
        (-128, &[0x80, 0x7f]),
        (-123_456, &[0xc0, 0xbb, 0x78]),
        (
            i64::MAX,
            &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00],
        ),
        (
            i64::MIN,
            &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x7f],
        ),
    ];

    for &(value, expected) in cases {
        let mut buf = Vec::new();
        let written = encode_i64(value, &mut buf);
        assert_eq!(written, expected.len(), "written len for {value}");
        assert_eq!(
            encoded_len_i64(value),
            expected.len(),
            "encoded_len for {value}"
        );
        assert_eq!(buf.as_slice(), expected, "bytes for {value}");
        assert_eq!(decode_i64(&buf), Ok((value, expected.len())));
        assert_eq!(decode_i64_lenient(&buf), Ok((value, expected.len())));
    }
}

#[test]
fn zigzag_table() {
    let table: &[(i64, u64)] = &[
        (0, 0),
        (-1, 1),
        (1, 2),
        (-2, 3),
        (2, 4),
        (-3, 5),
        (3, 6),
        (-64, 127),
        (64, 128),
        (-2_147_483_648, 4_294_967_295),
        (2_147_483_647, 4_294_967_294),
    ];

    for &(signed, unsigned) in table {
        assert_eq!(zigzag_encode(signed), unsigned, "encode {signed}");
        assert_eq!(zigzag_decode(unsigned), signed, "decode {unsigned}");
    }
}

#[test]
fn zigzag_bijection_extremes() {
    let extremes_64: &[i64] = &[
        i64::MIN,
        i64::MIN + 1,
        i64::MIN / 2,
        -1,
        0,
        1,
        i64::MAX / 2,
        i64::MAX - 1,
        i64::MAX,
    ];
    assert_eq!(zigzag_encode(i64::MIN), u64::MAX);
    assert_eq!(zigzag_encode(i64::MAX), u64::MAX - 1);
    assert_eq!(zigzag_decode(u64::MAX), i64::MIN);
    assert_eq!(zigzag_decode(u64::MAX - 1), i64::MAX);

    for &v in extremes_64 {
        let z = zigzag_encode(v);
        assert_eq!(zigzag_decode(z), v);

        // Also round-trip zigzag values through unsigned LEB128.
        let mut buf = Vec::new();
        let n = encode_u64(z, &mut buf);
        let (decoded_z, consumed) = decode_u64(&buf).expect("canonical zigzag varint");
        assert_eq!(consumed, n);
        assert_eq!(zigzag_decode(decoded_z), v);
    }

    let extremes_32: &[i32] = &[
        i32::MIN,
        i32::MIN + 1,
        -2,
        -1,
        0,
        1,
        2,
        i32::MAX - 1,
        i32::MAX,
    ];
    assert_eq!(zigzag_encode_i32(i32::MIN), u32::MAX);
    assert_eq!(zigzag_encode_i32(i32::MAX), u32::MAX - 1);
    for &v in extremes_32 {
        assert_eq!(zigzag_decode_i32(zigzag_encode_i32(v)), v);
    }
}

#[test]
fn empty_input_errors() {
    assert_eq!(decode_u64(&[]), Err(VarintError::Empty));
    assert_eq!(decode_u64_lenient(&[]), Err(VarintError::Empty));
    assert_eq!(decode_i64(&[]), Err(VarintError::Empty));
    assert_eq!(decode_i64_lenient(&[]), Err(VarintError::Empty));
    assert_eq!(decode_u32(&[]), Err(VarintError::Empty));
    assert_eq!(decode_u32_lenient(&[]), Err(VarintError::Empty));
    assert_eq!(decode_i32(&[]), Err(VarintError::Empty));
    assert_eq!(decode_i32_lenient(&[]), Err(VarintError::Empty));
}

#[test]
fn truncated_input_errors() {
    let cases_64: &[&[u8]] = &[
        &[0x80],
        &[0xff],
        &[0x80, 0x80],
        &[0xac, 0x82, 0xff],
        &[0x80; 9],
    ];
    for &buf in cases_64 {
        assert_eq!(decode_u64(buf), Err(VarintError::Truncated));
        assert_eq!(decode_u64_lenient(buf), Err(VarintError::Truncated));
        assert_eq!(decode_i64(buf), Err(VarintError::Truncated));
        assert_eq!(decode_i64_lenient(buf), Err(VarintError::Truncated));
    }

    let cases_32: &[&[u8]] = &[&[0x80], &[0xff, 0x80], &[0x80; 4]];
    for &buf in cases_32 {
        assert_eq!(decode_u32(buf), Err(VarintError::Truncated));
        assert_eq!(decode_u32_lenient(buf), Err(VarintError::Truncated));
        assert_eq!(decode_i32(buf), Err(VarintError::Truncated));
        assert_eq!(decode_i32_lenient(buf), Err(VarintError::Truncated));
    }
}

#[test]
fn eleven_byte_overflow() {
    // 11-byte encodings (even for 0 or -1) exceed the 10-byte limit and must overflow.
    let eleven_zero = [
        0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00,
    ];
    let eleven_one = [
        0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01,
    ];
    let eleven_neg = [
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
    ];
    let ten_continuing = [0x80; 10];

    for buf in [
        &eleven_zero[..],
        &eleven_one[..],
        &eleven_neg[..],
        &ten_continuing[..],
    ] {
        assert_eq!(decode_u64(buf), Err(VarintError::Overflow));
        assert_eq!(decode_u64_lenient(buf), Err(VarintError::Overflow));
        assert_eq!(decode_i64(buf), Err(VarintError::Overflow));
        assert_eq!(decode_i64_lenient(buf), Err(VarintError::Overflow));
    }
}

#[test]
fn tenth_byte_overflow_u64() {
    for bad_last in [0x02u8, 0x03, 0x04, 0x40, 0x7f, 0x80, 0xff] {
        let mut buf = [0x80u8; 10];
        buf[9] = bad_last;
        assert_eq!(
            decode_u64(&buf),
            Err(VarintError::Overflow),
            "10th byte {bad_last:#04x}"
        );
        assert_eq!(
            decode_u64_lenient(&buf),
            Err(VarintError::Overflow),
            "lenient 10th byte {bad_last:#04x}"
        );
    }

    // 10th byte == 0x01 sets bit 63 and is valid.
    let mut valid = [0x80u8; 10];
    valid[9] = 0x01;
    assert_eq!(decode_u64(&valid), Ok((1u64 << 63, 10)));
}

#[test]
fn tenth_byte_overflow_i64() {
    // For i64, the 10th byte may only be 0x00 (sign 0) or 0x7f (sign 1).
    for bad_last in [0x01u8, 0x02, 0x3f, 0x40, 0x7e, 0x80, 0xff] {
        let mut buf = [0x80u8; 10];
        buf[9] = bad_last;
        assert_eq!(
            decode_i64(&buf),
            Err(VarintError::Overflow),
            "i64 10th byte {bad_last:#04x}"
        );
        assert_eq!(
            decode_i64_lenient(&buf),
            Err(VarintError::Overflow),
            "i64 lenient 10th byte {bad_last:#04x}"
        );
    }
}

#[test]
fn non_canonical_u64_rejected() {
    let cases: &[&[u8]] = &[
        &[0x80, 0x00],                                                 // 0 in 2 bytes
        &[0x81, 0x00],                                                 // 1 in 2 bytes
        &[0xff, 0x00],                                                 // 127 in 2 bytes
        &[0x80, 0x80, 0x00],                                           // 0 in 3 bytes
        &[0x80, 0x81, 0x00],                                           // 128 in 3 bytes
        &[0xac, 0x82, 0x00],                                           // 300 in 3 bytes
        &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00], // 0 in 10 bytes
    ];

    for &buf in cases {
        assert_eq!(
            decode_u64(buf),
            Err(VarintError::NonCanonical),
            "buf={buf:02x?}"
        );
    }
}

#[test]
fn non_canonical_i64_rejected() {
    let cases: &[&[u8]] = &[
        &[0x80, 0x00],                                                 // 0 in 2 bytes
        &[0xbf, 0x00],                                                 // 63 in 2 bytes
        &[0xff, 0x7f],                                                 // -1 in 2 bytes
        &[0xc0, 0x7f],                                                 // -64 in 2 bytes
        &[0x80, 0x80, 0x00],                                           // 0 in 3 bytes
        &[0xff, 0xff, 0x7f],                                           // -1 in 3 bytes
        &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00], // 0 in 10 bytes
        &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f], // -1 in 10 bytes
    ];

    for &buf in cases {
        assert_eq!(
            decode_i64(buf),
            Err(VarintError::NonCanonical),
            "buf={buf:02x?}"
        );
    }
}

#[test]
fn lenient_u64_accepts_non_canonical_rejects_overflow() {
    assert_eq!(decode_u64_lenient(&[0x80, 0x00]), Ok((0, 2)));
    assert_eq!(decode_u64_lenient(&[0x81, 0x00]), Ok((1, 2)));
    assert_eq!(decode_u64_lenient(&[0xac, 0x82, 0x00]), Ok((300, 3)));
    assert_eq!(
        decode_u64_lenient(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00]),
        Ok((0, 10))
    );
    assert_eq!(
        decode_u64_lenient(&[0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00]),
        Ok((1, 10))
    );

    // Overflow still rejected in lenient mode.
    assert_eq!(
        decode_u64_lenient(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02]),
        Err(VarintError::Overflow)
    );
    assert_eq!(
        decode_u64_lenient(&[
            0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00
        ]),
        Err(VarintError::Overflow)
    );
}

#[test]
fn lenient_i64_accepts_non_canonical_rejects_overflow() {
    assert_eq!(decode_i64_lenient(&[0x80, 0x00]), Ok((0, 2)));
    assert_eq!(decode_i64_lenient(&[0xbf, 0x00]), Ok((63, 2)));
    assert_eq!(decode_i64_lenient(&[0xff, 0x7f]), Ok((-1, 2)));
    assert_eq!(decode_i64_lenient(&[0xc0, 0x7f]), Ok((-64, 2)));
    assert_eq!(
        decode_i64_lenient(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f]),
        Ok((-1, 10))
    );

    assert_eq!(
        decode_i64_lenient(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01]),
        Err(VarintError::Overflow)
    );
    assert_eq!(
        decode_i64_lenient(&[
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f
        ]),
        Err(VarintError::Overflow)
    );
}

#[test]
fn u32_valid_and_range_rejection() {
    for &v in &[
        0u32,
        1,
        127,
        128,
        16_383,
        16_384,
        1 << 28,
        u32::MAX - 1,
        u32::MAX,
    ] {
        let mut buf = Vec::new();
        let n = encode_u32(v, &mut buf);
        assert_eq!(n, encoded_len_u32(v));
        assert!((1..=MAX_ENCODED_LEN_U32).contains(&n));
        assert_eq!(decode_u32(&buf), Ok((v, n)));
        assert_eq!(decode_u32_lenient(&buf), Ok((v, n)));
    }

    // u32::MAX + 1 must be rejected as Overflow.
    let mut over = Vec::new();
    encode_u64(u64::from(u32::MAX) + 1, &mut over);
    assert_eq!(over, &[0x80, 0x80, 0x80, 0x80, 0x10]);
    assert_eq!(decode_u32(&over), Err(VarintError::Overflow));
    assert_eq!(decode_u32_lenient(&over), Err(VarintError::Overflow));

    // Any 5th byte > 0x0f or 6-byte sequence must overflow.
    assert_eq!(
        decode_u32(&[0xff, 0xff, 0xff, 0xff, 0x10]),
        Err(VarintError::Overflow)
    );
    assert_eq!(
        decode_u32(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00]),
        Err(VarintError::Overflow)
    );
    assert_eq!(
        decode_u32_lenient(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00]),
        Err(VarintError::Overflow)
    );

    // Non-canonical u32 within 5 bytes: rejected strictly, accepted leniently.
    assert_eq!(decode_u32(&[0x80, 0x00]), Err(VarintError::NonCanonical));
    assert_eq!(decode_u32_lenient(&[0x80, 0x00]), Ok((0, 2)));
    assert_eq!(
        decode_u32(&[0x80, 0x80, 0x80, 0x80, 0x00]),
        Err(VarintError::NonCanonical)
    );
    assert_eq!(
        decode_u32_lenient(&[0x80, 0x80, 0x80, 0x80, 0x00]),
        Ok((0, 5))
    );
}

#[test]
fn i32_valid_and_range_rejection() {
    for &v in &[
        i32::MIN,
        i32::MIN + 1,
        -65,
        -64,
        -1,
        0,
        1,
        63,
        64,
        i32::MAX - 1,
        i32::MAX,
    ] {
        let mut buf = Vec::new();
        let n = encode_i32(v, &mut buf);
        assert_eq!(n, encoded_len_i32(v));
        assert!((1..=MAX_ENCODED_LEN_I32).contains(&n));
        assert_eq!(decode_i32(&buf), Ok((v, n)));
        assert_eq!(decode_i32_lenient(&buf), Ok((v, n)));
    }

    let mut above_max = Vec::new();
    encode_i64(i64::from(i32::MAX) + 1, &mut above_max);
    assert_eq!(decode_i32(&above_max), Err(VarintError::Overflow));
    assert_eq!(decode_i32_lenient(&above_max), Err(VarintError::Overflow));

    let mut below_min = Vec::new();
    encode_i64(i64::from(i32::MIN) - 1, &mut below_min);
    assert_eq!(decode_i32(&below_min), Err(VarintError::Overflow));
    assert_eq!(decode_i32_lenient(&below_min), Err(VarintError::Overflow));

    // Non-canonical i32 within 5 bytes: rejected strictly, accepted leniently.
    assert_eq!(decode_i32(&[0xff, 0x7f]), Err(VarintError::NonCanonical));
    assert_eq!(decode_i32_lenient(&[0xff, 0x7f]), Ok((-1, 2)));
    assert_eq!(
        decode_i32(&[0x80, 0x80, 0x80, 0x80, 0x00]),
        Err(VarintError::NonCanonical)
    );
    assert_eq!(
        decode_i32_lenient(&[0x80, 0x80, 0x80, 0x80, 0x00]),
        Ok((0, 5))
    );
}

#[test]
fn encoded_len_u64_boundaries() {
    assert_eq!(encoded_len_u64(0), 1);
    assert_eq!(encoded_len_u64(1), 1);

    for k in 1..=9u32 {
        let boundary = 1u64 << (7 * k);
        let below = boundary - 1;
        assert_eq!(encoded_len_u64(below), k as usize, "2^(7*{k}) - 1");
        assert_eq!(encoded_len_u64(boundary), (k + 1) as usize, "2^(7*{k})");

        for v in [below, boundary] {
            let mut buf = Vec::new();
            let written = encode_u64(v, &mut buf);
            assert_eq!(written, encoded_len_u64(v));
            assert!((1..=MAX_ENCODED_LEN_U64).contains(&written));
            assert_eq!(decode_u64(&buf), Ok((v, written)));
        }
    }

    assert_eq!(encoded_len_u64(u64::MAX), MAX_ENCODED_LEN_U64);
}

#[test]
fn encoded_len_i64_boundaries() {
    assert_eq!(encoded_len_i64(0), 1);
    assert_eq!(encoded_len_i64(-1), 1);

    for k in 1..=9u32 {
        let pos_boundary = 1i64 << (7 * k - 1);
        let neg_boundary = -pos_boundary;

        assert_eq!(
            encoded_len_i64(pos_boundary - 1),
            k as usize,
            "pos below k={k}"
        );
        assert_eq!(
            encoded_len_i64(pos_boundary),
            (k + 1) as usize,
            "pos at k={k}"
        );
        assert_eq!(encoded_len_i64(neg_boundary), k as usize, "neg at k={k}");
        assert_eq!(
            encoded_len_i64(neg_boundary - 1),
            (k + 1) as usize,
            "neg below k={k}"
        );

        for v in [
            pos_boundary - 1,
            pos_boundary,
            neg_boundary,
            neg_boundary - 1,
        ] {
            let mut buf = Vec::new();
            let written = encode_i64(v, &mut buf);
            assert_eq!(written, encoded_len_i64(v));
            assert!((1..=MAX_ENCODED_LEN_I64).contains(&written));
            assert_eq!(decode_i64(&buf), Ok((v, written)));
        }
    }

    assert_eq!(encoded_len_i64(i64::MAX), MAX_ENCODED_LEN_I64);
    assert_eq!(encoded_len_i64(i64::MIN), MAX_ENCODED_LEN_I64);
}

#[test]
fn encoded_len_u32_and_i32_boundaries() {
    for k in 1..=4u32 {
        let u_boundary = 1u32 << (7 * k);
        assert_eq!(encoded_len_u32(u_boundary - 1), k as usize);
        assert_eq!(encoded_len_u32(u_boundary), (k + 1) as usize);

        let s_boundary = 1i32 << (7 * k - 1);
        assert_eq!(encoded_len_i32(s_boundary - 1), k as usize);
        assert_eq!(encoded_len_i32(s_boundary), (k + 1) as usize);
        assert_eq!(encoded_len_i32(-s_boundary), k as usize);
        assert_eq!(encoded_len_i32(-s_boundary - 1), (k + 1) as usize);
    }

    assert_eq!(encoded_len_u32(u32::MAX), MAX_ENCODED_LEN_U32);
    assert_eq!(encoded_len_i32(i32::MAX), MAX_ENCODED_LEN_I32);
    assert_eq!(encoded_len_i32(i32::MIN), MAX_ENCODED_LEN_I32);
}

#[test]
fn reader_sequencing_mixed_types() {
    let mut buf = Vec::new();
    let n1 = encode_u64(0, &mut buf);
    let n2 = encode_u64(300, &mut buf);
    let n3 = encode_i64(-65, &mut buf);
    let n4 = encode_u32(u32::MAX, &mut buf);
    let n5 = encode_i32(i32::MIN, &mut buf);
    let n6 = encode_i64(i64::MAX, &mut buf);
    let n7 = encode_u64(u64::MAX, &mut buf);
    let trailer = b"payload";
    buf.extend_from_slice(trailer);

    let mut reader = VarintReader::new(&buf);
    assert_eq!(reader.offset(), 0);
    assert!(!reader.is_empty());
    assert_eq!(reader.remaining().len(), buf.len());

    assert_eq!(reader.next_u64(), Ok(0));
    assert_eq!(reader.offset(), n1);

    assert_eq!(reader.next_u64(), Ok(300));
    assert_eq!(reader.offset(), n1 + n2);

    assert_eq!(reader.next_i64(), Ok(-65));
    assert_eq!(reader.offset(), n1 + n2 + n3);

    assert_eq!(reader.next_u32(), Ok(u32::MAX));
    assert_eq!(reader.offset(), n1 + n2 + n3 + n4);

    assert_eq!(reader.next_i32(), Ok(i32::MIN));
    assert_eq!(reader.offset(), n1 + n2 + n3 + n4 + n5);

    assert_eq!(reader.next_i64(), Ok(i64::MAX));
    assert_eq!(reader.offset(), n1 + n2 + n3 + n4 + n5 + n6);

    assert_eq!(reader.next_u64(), Ok(u64::MAX));
    let total_varints = n1 + n2 + n3 + n4 + n5 + n6 + n7;
    assert_eq!(reader.offset(), total_varints);
    assert_eq!(reader.remaining(), trailer);
    assert!(!reader.is_empty());
}

#[test]
fn reader_error_offsets_and_state_preservation() {
    // 1. Empty at EOF after valid reads.
    let mut buf = Vec::new();
    encode_u64(128, &mut buf); // 2 bytes
    encode_i64(-1, &mut buf); // 1 byte
    let mut r = VarintReader::new(&buf);
    assert_eq!(r.next_u64(), Ok(128));
    assert_eq!(r.next_i64(), Ok(-1));
    assert!(r.is_empty());
    assert_eq!(r.remaining(), &[]);
    assert_eq!(
        r.next_u64(),
        Err(VarintReadError {
            offset: 3,
            kind: VarintError::Empty,
        })
    );

    // 2. NonCanonical mid-stream: reports exact offset, does NOT advance, recoverable with lenient.
    let mut nc_buf = Vec::new();
    encode_u64(300, &mut nc_buf); // offset 0..2
    nc_buf.extend_from_slice(&[0x80, 0x00]); // offset 2..4 (non-canonical 0)
    encode_u64(42, &mut nc_buf); // offset 4..5
    let mut r = VarintReader::new(&nc_buf);
    assert_eq!(r.next_u64(), Ok(300));
    assert_eq!(
        r.next_u64(),
        Err(VarintReadError {
            offset: 2,
            kind: VarintError::NonCanonical,
        })
    );
    assert_eq!(r.offset(), 2);
    assert_eq!(r.next_u64_lenient(), Ok(0));
    assert_eq!(r.offset(), 4);
    assert_eq!(r.next_u64(), Ok(42));
    assert!(r.is_empty());

    // 3. Truncated mid-stream.
    let mut tr_buf = Vec::new();
    encode_u64(7, &mut tr_buf); // offset 0..1
    tr_buf.extend_from_slice(&[0x80, 0x81]); // offset 1..3 (truncated)
    let mut r = VarintReader::new(&tr_buf);
    assert_eq!(r.next_u64(), Ok(7));
    assert_eq!(
        r.next_u64(),
        Err(VarintReadError {
            offset: 1,
            kind: VarintError::Truncated,
        })
    );
    assert_eq!(r.offset(), 1);
    assert_eq!(r.remaining(), &[0x80, 0x81]);

    // 4. Overflow mid-stream.
    let mut ov_buf = Vec::new();
    encode_i64(-65, &mut ov_buf); // offset 0..2
    ov_buf.extend_from_slice(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02]);
    let mut r = VarintReader::new(&ov_buf);
    assert_eq!(r.next_i64(), Ok(-65));
    assert_eq!(
        r.next_u64(),
        Err(VarintReadError {
            offset: 2,
            kind: VarintError::Overflow,
        })
    );
    assert_eq!(r.offset(), 2);
}

#[test]
fn fixed_seed_random_roundtrip_sweep() {
    let mut rng = XorShift64::new(0x5EED_CAFE_BEEF_2511);
    let mut buf = Vec::with_capacity(16);

    // Sweep across every bit width 0..=64 so all encoded lengths 1..=10 are heavily exercised.
    for width in 0..=64u32 {
        let mask = if width == 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };

        for _ in 0..128 {
            let u = rng.next_u64() & mask;
            buf.clear();
            let written = encode_u64(u, &mut buf);
            assert_eq!(written, encoded_len_u64(u));
            assert!((1..=MAX_ENCODED_LEN_U64).contains(&written));
            assert_eq!(decode_u64(&buf), Ok((u, written)));
            assert_eq!(decode_u64_lenient(&buf), Ok((u, written)));

            // Signed i64 with both positive and negative values of matching magnitude.
            let raw = rng.next_u64();
            let s = if (raw & 1) == 0 {
                u as i64
            } else {
                !(u as i64)
            };
            buf.clear();
            let swritten = encode_i64(s, &mut buf);
            assert_eq!(swritten, encoded_len_i64(s));
            assert!((1..=MAX_ENCODED_LEN_I64).contains(&swritten));
            assert_eq!(decode_i64(&buf), Ok((s, swritten)));
            assert_eq!(decode_i64_lenient(&buf), Ok((s, swritten)));

            // Zigzag bijection check.
            let z = zigzag_encode(s);
            assert_eq!(zigzag_decode(z), s);
            assert_eq!(zigzag_encode(zigzag_decode(u)), u);

            // u32 / i32 sweep.
            let u32_val = u as u32;
            buf.clear();
            let u32_written = encode_u32(u32_val, &mut buf);
            assert_eq!(u32_written, encoded_len_u32(u32_val));
            assert!((1..=MAX_ENCODED_LEN_U32).contains(&u32_written));
            assert_eq!(decode_u32(&buf), Ok((u32_val, u32_written)));

            let i32_val = s as i32;
            buf.clear();
            let i32_written = encode_i32(i32_val, &mut buf);
            assert_eq!(i32_written, encoded_len_i32(i32_val));
            assert!((1..=MAX_ENCODED_LEN_I32).contains(&i32_written));
            assert_eq!(decode_i32(&buf), Ok((i32_val, i32_written)));
            assert_eq!(zigzag_decode_i32(zigzag_encode_i32(i32_val)), i32_val);
        }
    }
}

#[test]
fn append_to_nonempty_buffer_and_error_display() {
    let mut buf = vec![0xde, 0xad];
    let n1 = encode_u64(300, &mut buf);
    let n2 = encode_i64(-65, &mut buf);
    assert_eq!(n1, 2);
    assert_eq!(n2, 2);
    assert_eq!(buf, vec![0xde, 0xad, 0xac, 0x02, 0xbf, 0x7f]);

    // Verify Display and Error::source implementations.
    for err in [
        VarintError::Empty,
        VarintError::Truncated,
        VarintError::Overflow,
        VarintError::NonCanonical,
    ] {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let read_err = VarintReadError {
            offset: 17,
            kind: err,
        };
        let read_msg = read_err.to_string();
        assert!(read_msg.contains("17"));
        assert!(read_msg.contains(&msg));
        assert!(read_err.source().is_some());
    }
}
