use debugger_profiler::leb128::{
    Leb128Error, LebReader, MAX_LEB128_LEN, decode_sleb128, decode_uleb128, encode_sleb128,
    encode_uleb128, sleb128_len, uleb128_len,
};

fn uleb(v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    let n = encode_uleb128(v, &mut out);
    assert_eq!(n, out.len(), "returned length for {v}");
    out
}

fn sleb(v: i64) -> Vec<u8> {
    let mut out = Vec::new();
    let n = encode_sleb128(v, &mut out);
    assert_eq!(n, out.len(), "returned length for {v}");
    out
}

/// Deterministic 64-bit LCG (Knuth MMIX constants).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    /// Spreads values across every encoded length by masking to a random width.
    fn next_varied(&mut self) -> u64 {
        let width = (self.next() >> 58) as u32 + 1; // 1..=64
        let raw = self.next();
        if width == 64 {
            raw
        } else {
            raw & ((1u64 << width) - 1)
        }
    }
}

#[test]
fn dwarf_uleb_spec_table() {
    let table: &[(u64, &[u8])] = &[
        (2, &[0x02]),
        (127, &[0x7f]),
        (128, &[0x80, 0x01]),
        (129, &[0x81, 0x01]),
        (130, &[0x82, 0x01]),
        (12857, &[0xb9, 0x64]),
    ];
    for &(v, bytes) in table {
        assert_eq!(uleb(v), bytes, "encode {v}");
        assert_eq!(decode_uleb128(bytes), Ok((v, bytes.len())), "decode {v}");
    }
}

#[test]
fn dwarf_sleb_spec_table() {
    let table: &[(i64, &[u8])] = &[
        (2, &[0x02]),
        (-2, &[0x7e]),
        (127, &[0xff, 0x00]),
        (-127, &[0x81, 0x7f]),
        (128, &[0x80, 0x01]),
        (-128, &[0x80, 0x7f]),
        (129, &[0x81, 0x01]),
        (-129, &[0xff, 0x7e]),
    ];
    for &(v, bytes) in table {
        assert_eq!(sleb(v), bytes, "encode {v}");
        assert_eq!(decode_sleb128(bytes), Ok((v, bytes.len())), "decode {v}");
    }
}

#[test]
fn zero_encodes_to_single_byte() {
    assert_eq!(uleb(0), [0x00]);
    assert_eq!(sleb(0), [0x00]);
    assert_eq!(decode_uleb128(&[0x00]), Ok((0, 1)));
    assert_eq!(decode_sleb128(&[0x00]), Ok((0, 1)));
    assert_eq!(uleb128_len(0), 1);
    assert_eq!(sleb128_len(0), 1);
}

#[test]
fn u64_max_round_trips_in_ten_bytes() {
    let bytes = uleb(u64::MAX);
    let mut expected = vec![0xff; 9];
    expected.push(0x01);
    assert_eq!(bytes, expected);
    assert_eq!(bytes.len(), MAX_LEB128_LEN);
    assert_eq!(decode_uleb128(&bytes), Ok((u64::MAX, 10)));
}

#[test]
fn i64_extremes_round_trip() {
    let min = sleb(i64::MIN);
    let mut expected_min = vec![0x80; 9];
    expected_min.push(0x7f);
    assert_eq!(min, expected_min);
    assert_eq!(decode_sleb128(&min), Ok((i64::MIN, 10)));

    let max = sleb(i64::MAX);
    let mut expected_max = vec![0xff; 9];
    expected_max.push(0x00);
    assert_eq!(max, expected_max);
    assert_eq!(decode_sleb128(&max), Ok((i64::MAX, 10)));

    assert_eq!(sleb(-1), [0x7f]);
    assert_eq!(decode_sleb128(&[0x7f]), Ok((-1, 1)));
}

#[test]
fn encode_appends_without_clobbering() {
    let mut out = vec![0xaa];
    assert_eq!(encode_uleb128(300, &mut out), 2);
    assert_eq!(encode_sleb128(-300, &mut out), 2);
    assert_eq!(out, [0xaa, 0xac, 0x02, 0xd4, 0x7d]);
}

#[test]
fn uleb_len_matches_encoding_at_boundaries() {
    for shift in 0..64 {
        for v in [
            1u64 << shift,
            (1u64 << shift) - 1,
            (1u64 << shift).wrapping_add(1),
        ] {
            assert_eq!(uleb128_len(v), uleb(v).len(), "len {v}");
        }
    }
    assert_eq!(uleb128_len(u64::MAX), 10);
    assert_eq!(uleb128_len(127), 1);
    assert_eq!(uleb128_len(128), 2);
}

#[test]
fn sleb_len_matches_encoding_at_boundaries() {
    for shift in 0..63 {
        let p = 1i64 << shift;
        for v in [p, p - 1, p + 1, -p, -p - 1, -p + 1] {
            assert_eq!(sleb128_len(v), sleb(v).len(), "len {v}");
        }
    }
    for v in [i64::MIN, i64::MAX, -1, 63, 64, -64, -65] {
        assert_eq!(sleb128_len(v), sleb(v).len(), "len {v}");
    }
    assert_eq!(sleb128_len(63), 1);
    assert_eq!(sleb128_len(64), 2);
    assert_eq!(sleb128_len(-64), 1);
    assert_eq!(sleb128_len(-65), 2);
}

#[test]
fn padded_non_canonical_uleb_decodes() {
    assert_eq!(decode_uleb128(&[0x80, 0x00]), Ok((0, 2)));
    assert_eq!(decode_uleb128(&[0x82, 0x80, 0x80, 0x00]), Ok((2, 4)));
    let mut ten = vec![0x80; 9];
    ten.push(0x00);
    assert_eq!(decode_uleb128(&ten), Ok((0, 10)));
}

#[test]
fn padded_non_canonical_sleb_decodes() {
    assert_eq!(decode_sleb128(&[0x80, 0x00]), Ok((0, 2)));
    assert_eq!(decode_sleb128(&[0xff, 0x7f]), Ok((-1, 2)));
    assert_eq!(decode_sleb128(&[0xfe, 0xff, 0x7f]), Ok((-2, 3)));
    let mut ten = vec![0xff; 9];
    ten.push(0x7f);
    assert_eq!(decode_sleb128(&ten), Ok((-1, 10)));
}

#[test]
fn decode_stops_at_terminator_and_ignores_trailing_bytes() {
    assert_eq!(
        decode_uleb128(&[0xe5, 0x8e, 0x26, 0xff, 0xff]),
        Ok((624_485, 3))
    );
    assert_eq!(decode_sleb128(&[0xc0, 0xbb, 0x78, 0x01]), Ok((-123_456, 3)));
}

#[test]
fn empty_input_is_eof_at_zero() {
    assert_eq!(
        decode_uleb128(&[]),
        Err(Leb128Error::UnexpectedEof { offset: 0 })
    );
    assert_eq!(
        decode_sleb128(&[]),
        Err(Leb128Error::UnexpectedEof { offset: 0 })
    );
}

#[test]
fn truncated_continuation_reports_offset() {
    assert_eq!(
        decode_uleb128(&[0x80]),
        Err(Leb128Error::UnexpectedEof { offset: 1 })
    );
    assert_eq!(
        decode_uleb128(&[0xff, 0xff, 0xff]),
        Err(Leb128Error::UnexpectedEof { offset: 3 })
    );
    assert_eq!(
        decode_sleb128(&[0x80, 0x80]),
        Err(Leb128Error::UnexpectedEof { offset: 2 })
    );
}

#[test]
fn eleven_byte_encoding_overflows() {
    let mut uleb_bytes = vec![0x80; 10];
    uleb_bytes.push(0x00);
    assert_eq!(
        decode_uleb128(&uleb_bytes),
        Err(Leb128Error::Overflow { offset: 9 })
    );
    let mut sleb_bytes = vec![0x80; 10];
    sleb_bytes.push(0x00);
    assert_eq!(
        decode_sleb128(&sleb_bytes),
        Err(Leb128Error::Overflow { offset: 9 })
    );
    // Overflow is detected even when the 11th byte is absent.
    assert_eq!(
        decode_uleb128(&[0x80; 10]),
        Err(Leb128Error::Overflow { offset: 9 })
    );
}

#[test]
fn uleb_tenth_byte_payload_overflow() {
    for last in [0x02u8, 0x03, 0x40, 0x7f] {
        let mut bytes = vec![0xff; 9];
        bytes.push(last);
        assert_eq!(
            decode_uleb128(&bytes),
            Err(Leb128Error::Overflow { offset: 9 }),
            "10th byte {last:#04x}"
        );
    }
    let mut ok = vec![0x80; 9];
    ok.push(0x01);
    assert_eq!(decode_uleb128(&ok), Ok((1u64 << 63, 10)));
}

#[test]
fn sleb_tenth_byte_overflow() {
    for last in [0x01u8, 0x02, 0x3f, 0x40, 0x7e] {
        let mut bytes = vec![0x80; 9];
        bytes.push(last);
        assert_eq!(
            decode_sleb128(&bytes),
            Err(Leb128Error::Overflow { offset: 9 }),
            "10th byte {last:#04x}"
        );
    }
}

#[test]
fn error_display_and_offset() {
    let eof = Leb128Error::UnexpectedEof { offset: 3 };
    let ovf = Leb128Error::Overflow { offset: 9 };
    assert_eq!(eof.offset(), 3);
    assert_eq!(ovf.offset(), 9);
    assert_eq!(
        eof.to_string(),
        "LEB128: unexpected end of input at offset 3"
    );
    assert_eq!(
        ovf.to_string(),
        "LEB128: value overflows 64 bits at offset 9"
    );
    let boxed: Box<dyn std::error::Error> = Box::new(ovf);
    assert!(boxed.to_string().contains("overflows"));
}

#[test]
fn reader_reads_mixed_sequence() {
    let mut buf = Vec::new();
    encode_uleb128(12857, &mut buf);
    buf.push(0x2a);
    encode_sleb128(-129, &mut buf);
    encode_uleb128(u64::MAX, &mut buf);
    encode_sleb128(i64::MIN, &mut buf);
    buf.push(0xff);

    let mut r = LebReader::new(&buf);
    assert_eq!(r.position(), 0);
    assert_eq!(r.remaining(), buf.len());
    assert_eq!(r.read_uleb(), Ok(12857));
    assert_eq!(r.position(), 2);
    assert_eq!(r.read_u8(), Ok(0x2a));
    assert_eq!(r.read_sleb(), Ok(-129));
    assert_eq!(r.position(), 5);
    assert_eq!(r.read_uleb(), Ok(u64::MAX));
    assert_eq!(r.read_sleb(), Ok(i64::MIN));
    assert_eq!(r.read_u8(), Ok(0xff));
    assert_eq!(r.position(), buf.len());
    assert_eq!(r.remaining(), 0);
    assert_eq!(
        r.read_u8(),
        Err(Leb128Error::UnexpectedEof { offset: buf.len() })
    );
}

#[test]
fn reader_position_unchanged_on_error() {
    // 0x05, then a truncated value starting at offset 1.
    let buf = [0x05, 0x80, 0x80];
    let mut r = LebReader::new(&buf);
    assert_eq!(r.read_uleb(), Ok(5));
    assert_eq!(r.read_uleb(), Err(Leb128Error::UnexpectedEof { offset: 3 }));
    assert_eq!(r.position(), 1);
    assert_eq!(r.read_sleb(), Err(Leb128Error::UnexpectedEof { offset: 3 }));
    assert_eq!(r.position(), 1);
    assert_eq!(r.remaining(), 2);
    // Raw reads still work from the unchanged position.
    assert_eq!(r.read_u8(), Ok(0x80));
    assert_eq!(r.position(), 2);
}

#[test]
fn reader_overflow_offset_is_absolute_and_position_kept() {
    let mut buf = vec![0x01];
    buf.extend_from_slice(&[0xff; 9]);
    buf.push(0x02);
    let mut r = LebReader::new(&buf);
    assert_eq!(r.read_u8(), Ok(0x01));
    assert_eq!(r.read_uleb(), Err(Leb128Error::Overflow { offset: 10 }));
    assert_eq!(r.read_sleb(), Err(Leb128Error::Overflow { offset: 10 }));
    assert_eq!(r.position(), 1);
    assert_eq!(r.remaining(), 10);
}

#[test]
fn reader_on_empty_buffer() {
    let mut r = LebReader::new(&[]);
    assert_eq!(r.remaining(), 0);
    assert_eq!(r.read_u8(), Err(Leb128Error::UnexpectedEof { offset: 0 }));
    assert_eq!(r.read_uleb(), Err(Leb128Error::UnexpectedEof { offset: 0 }));
    assert_eq!(r.read_sleb(), Err(Leb128Error::UnexpectedEof { offset: 0 }));
    assert_eq!(r.position(), 0);
}

#[test]
fn remaining_tracks_consumption() {
    let buf = [0x81, 0x01, 0x7f, 0x00];
    let mut r = LebReader::new(&buf);
    assert_eq!(r.remaining(), 4);
    r.read_uleb().expect("uleb");
    assert_eq!(r.remaining(), 2);
    r.read_sleb().expect("sleb");
    assert_eq!(r.remaining(), 1);
    r.read_u8().expect("u8");
    assert_eq!(r.remaining(), 0);
}

#[test]
fn lcg_uleb_round_trip_1000() {
    let mut rng = Lcg(0x5eed_0001);
    let mut stream = Vec::new();
    let mut values = Vec::new();
    for _ in 0..1000 {
        let v = rng.next_varied();
        let enc = uleb(v);
        assert_eq!(enc.len(), uleb128_len(v), "len {v}");
        assert_eq!(decode_uleb128(&enc), Ok((v, enc.len())), "round trip {v}");
        stream.extend_from_slice(&enc);
        values.push(v);
    }
    let mut r = LebReader::new(&stream);
    for &v in &values {
        assert_eq!(r.read_uleb(), Ok(v));
    }
    assert_eq!(r.remaining(), 0);
}

#[test]
fn lcg_sleb_round_trip_1000() {
    let mut rng = Lcg(0x5eed_0002);
    let mut stream = Vec::new();
    let mut values = Vec::new();
    for i in 0..1000 {
        let mag = rng.next_varied() as i64;
        let v = if i % 2 == 0 { mag } else { mag.wrapping_neg() };
        let enc = sleb(v);
        assert_eq!(enc.len(), sleb128_len(v), "len {v}");
        assert_eq!(decode_sleb128(&enc), Ok((v, enc.len())), "round trip {v}");
        stream.extend_from_slice(&enc);
        values.push(v);
    }
    let mut r = LebReader::new(&stream);
    for &v in &values {
        assert_eq!(r.read_sleb(), Ok(v));
    }
    assert_eq!(r.remaining(), 0);
}

#[test]
fn lcg_is_deterministic() {
    let mut a = Lcg(7);
    let mut b = Lcg(7);
    let sa: Vec<u64> = (0..16).map(|_| a.next_varied()).collect();
    let sb: Vec<u64> = (0..16).map(|_| b.next_varied()).collect();
    assert_eq!(sa, sb);
    let mut bytes = Vec::new();
    for v in &sa {
        encode_uleb128(*v, &mut bytes);
    }
    let mut again = Vec::new();
    for v in &sb {
        encode_uleb128(*v, &mut again);
    }
    assert_eq!(bytes, again);
}
