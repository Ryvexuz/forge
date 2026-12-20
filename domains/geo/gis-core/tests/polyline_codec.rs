use gis_core::polyline_codec::{
    LatLon, PolylineError, Precision, decode, decode_values, encode, encode_value,
};

fn assert_approx_eq(a: f64, b: f64, eps: f64) {
    assert!(
        (a - b).abs() <= eps,
        "expected {a} to be within {eps} of {b} (diff = {})",
        (a - b).abs()
    );
}

#[test]
fn canonical_google_example() {
    let points = [
        LatLon::new(38.5, -120.2),
        LatLon::new(40.7, -120.95),
        LatLon::new(43.252, -126.453),
    ];
    let expected = "_p~iF~ps|U_ulLnnqC_mqNvxq`@";

    let encoded = encode(&points, Precision::E5).expect("canonical example encodes");
    assert_eq!(encoded, expected);

    let decoded = decode(expected, Precision::E5).expect("canonical example decodes");
    assert_eq!(decoded.len(), points.len());
    for (got, want) in decoded.iter().zip(points.iter()) {
        assert_approx_eq(got.lat, want.lat, 1e-12);
        assert_approx_eq(got.lon, want.lon, 1e-12);
    }

    let reencoded = encode(&decoded, Precision::E5).expect("canonical re-encode");
    assert_eq!(reencoded, expected);
}

#[test]
fn single_point_round_trip() {
    let pt = [LatLon::new(37.77493, -122.41942)];
    let s = encode(&pt, Precision::E5).expect("single point encodes");
    assert!(!s.is_empty());

    let decoded = decode(&s, Precision::E5).expect("single point decodes");
    assert_eq!(decoded.len(), 1);
    assert_approx_eq(decoded[0].lat, pt[0].lat, 1e-12);
    assert_approx_eq(decoded[0].lon, pt[0].lon, 1e-12);
    assert_eq!(encode(&decoded, Precision::E5).unwrap(), s);
}

#[test]
fn zero_point_encodes_to_double_question_mark() {
    let pts = [LatLon::new(0.0, 0.0)];
    let s = encode(&pts, Precision::E5).expect("zero point encodes");
    assert_eq!(s, "??");

    let decoded = decode("??", Precision::E5).expect("zero point decodes");
    assert_eq!(decoded, vec![LatLon::new(0.0, 0.0)]);
    assert!(decoded[0].lat.is_sign_positive());
    assert!(decoded[0].lon.is_sign_positive());
}

#[test]
fn negative_zero_and_tiny_negative_normalize_to_positive_zero() {
    let pts = [
        LatLon::new(-0.0, -0.0),
        LatLon::new(-1e-9, -4.9e-6),
        LatLon::new(0.0, -0.0),
    ];
    let s = encode(&pts, Precision::E5).expect("negative zero encodes");
    assert_eq!(s, "??????");

    let decoded = decode(&s, Precision::E5).expect("negative zero decodes");
    assert_eq!(decoded.len(), 3);
    for pt in decoded {
        assert_eq!(pt.lat, 0.0);
        assert_eq!(pt.lon, 0.0);
        assert!(pt.lat.is_sign_positive());
        assert!(pt.lon.is_sign_positive());
    }
}

#[test]
fn precision_e6_round_trip() {
    let pts = [
        LatLon::new(52.520008, 13.404954),
        LatLon::new(48.856613, 2.352222),
        LatLon::new(-33.868820, 151.209290),
    ];
    let s6 = encode(&pts, Precision::E6).expect("E6 encodes");
    let s5 = encode(&pts, Precision::E5).expect("E5 encodes");
    assert_ne!(s6, s5);

    let decoded = decode(&s6, Precision::E6).expect("E6 decodes");
    assert_eq!(decoded.len(), pts.len());
    for (got, want) in decoded.iter().zip(pts.iter()) {
        assert_approx_eq(got.lat, want.lat, 1e-12);
        assert_approx_eq(got.lon, want.lon, 1e-12);
    }
    assert_eq!(encode(&decoded, Precision::E6).unwrap(), s6);
}

#[test]
fn precision_1_and_7_round_trip() {
    let p1 = Precision::new(1).expect("precision 1 valid");
    let p7 = Precision::new(7).expect("precision 7 valid");
    assert_eq!(p1.digits(), 1);
    assert_eq!(p7.digits(), 7);

    let pts_p1 = [
        LatLon::new(12.3, -45.6),
        LatLon::new(-89.9, 179.9),
        LatLon::new(0.0, 0.0),
    ];
    let enc1 = encode(&pts_p1, p1).expect("p1 encodes");
    let dec1 = decode(&enc1, p1).expect("p1 decodes");
    for (got, want) in dec1.iter().zip(pts_p1.iter()) {
        assert_approx_eq(got.lat, want.lat, 1e-12);
        assert_approx_eq(got.lon, want.lon, 1e-12);
    }
    assert_eq!(encode(&dec1, p1).unwrap(), enc1);

    // Includes full -180 -> +180 antimeridian jump (delta = 3.6e9, 7 chunks).
    let pts_p7 = [
        LatLon::new(37.7749295, -180.0),
        LatLon::new(-37.7749295, 180.0),
        LatLon::new(89.9999999, -179.9999999),
    ];
    let enc7 = encode(&pts_p7, p7).expect("p7 encodes");
    let dec7 = decode(&enc7, p7).expect("p7 decodes");
    for (got, want) in dec7.iter().zip(pts_p7.iter()) {
        assert_approx_eq(got.lat, want.lat, 1e-12);
        assert_approx_eq(got.lon, want.lon, 1e-12);
    }
    assert_eq!(encode(&dec7, p7).unwrap(), enc7);
}

#[test]
fn precision_validation_bounds() {
    assert_eq!(Precision::new(0), Err(PolylineError::BadPrecision));
    assert_eq!(Precision::new(8), Err(PolylineError::BadPrecision));
    assert_eq!(Precision::new(u8::MAX), Err(PolylineError::BadPrecision));
    assert_eq!(Precision::try_from(0), Err(PolylineError::BadPrecision));
    assert_eq!(Precision::try_from(9), Err(PolylineError::BadPrecision));

    for d in 1..=7 {
        let p = Precision::new(d).expect("valid precision");
        assert_eq!(Precision::try_from(d), Ok(p));
        assert_eq!(p.digits(), d);
    }
    assert_eq!(Precision::E5.digits(), 5);
    assert_eq!(Precision::E6.digits(), 6);
}

#[test]
fn pole_and_antimeridian_bounds_round_trip() {
    let corners = [
        LatLon::new(90.0, 180.0),
        LatLon::new(-90.0, -180.0),
        LatLon::new(90.0, -180.0),
        LatLon::new(-90.0, 180.0),
        LatLon::new(90.0, 0.0),
        LatLon::new(-90.0, 0.0),
    ];

    for digits in [1, 5, 6, 7] {
        let p = Precision::new(digits).unwrap();
        let encoded = encode(&corners, p).expect("bounds encode");
        let decoded = decode(&encoded, p).expect("bounds decode");
        assert_eq!(decoded, corners);
        assert_eq!(encode(&decoded, p).unwrap(), encoded);
    }
}

#[test]
fn lat_out_of_range_rejected() {
    assert_eq!(
        encode(&[LatLon::new(90.000001, 0.0)], Precision::E5),
        Err(PolylineError::LatOutOfRange(0))
    );
    assert_eq!(
        encode(
            &[LatLon::new(10.0, 20.0), LatLon::new(-90.000001, 0.0)],
            Precision::E6
        ),
        Err(PolylineError::LatOutOfRange(1))
    );
}

#[test]
fn lon_out_of_range_rejected() {
    assert_eq!(
        encode(&[LatLon::new(0.0, 180.000001)], Precision::E5),
        Err(PolylineError::LonOutOfRange(0))
    );
    assert_eq!(
        encode(
            &[LatLon::new(0.0, 0.0), LatLon::new(45.0, -180.000001),],
            Precision::E5
        ),
        Err(PolylineError::LonOutOfRange(1))
    );
}

#[test]
fn non_finite_coordinates_rejected() {
    assert_eq!(
        encode(&[LatLon::new(f64::NAN, 0.0)], Precision::E5),
        Err(PolylineError::NonFinite(0))
    );
    assert_eq!(
        encode(&[LatLon::new(0.0, f64::NAN)], Precision::E5),
        Err(PolylineError::NonFinite(0))
    );
    assert_eq!(
        encode(
            &[LatLon::new(1.0, 2.0), LatLon::new(f64::INFINITY, 0.0)],
            Precision::E5
        ),
        Err(PolylineError::NonFinite(1))
    );
    assert_eq!(
        encode(
            &[
                LatLon::new(1.0, 2.0),
                LatLon::new(3.0, 4.0),
                LatLon::new(0.0, f64::NEG_INFINITY),
            ],
            Precision::E5
        ),
        Err(PolylineError::NonFinite(2))
    );
}

#[test]
fn invalid_chars_rejected_with_byte_offset() {
    // Byte 62 ('>') is one below '?' (63).
    assert_eq!(
        decode(">?", Precision::E5),
        Err(PolylineError::InvalidChar(0))
    );
    assert_eq!(decode_values("? "), Err(PolylineError::InvalidChar(1)));
    // Byte 127 (DEL) is one above '~' (126).
    assert_eq!(
        decode("??\x7f?", Precision::E5),
        Err(PolylineError::InvalidChar(2))
    );
    // Non-ASCII UTF-8 sequence.
    assert_eq!(
        decode("??é", Precision::E5),
        Err(PolylineError::InvalidChar(2))
    );
    // Embedded NUL byte.
    assert_eq!(decode_values("_p~iF\0"), Err(PolylineError::InvalidChar(5)));
}

#[test]
fn truncated_trailing_continuation_chunk_rejected() {
    // '_' is 95 = 63 + 32 (continuation bit set, payload 0).
    assert_eq!(decode("_", Precision::E5), Err(PolylineError::Truncated));
    assert_eq!(decode_values("~"), Err(PolylineError::Truncated));
    assert_eq!(
        decode("_p~iF~ps|U_", Precision::E5),
        Err(PolylineError::Truncated)
    );
    // 7 continuation chunks ending at EOF is truncated.
    assert_eq!(decode_values("~~~~~~~"), Err(PolylineError::Truncated));
}

#[test]
fn overflow_more_than_seven_chunks_rejected() {
    // 8 chunks: 7 continuation chunks + 1 terminator.
    assert_eq!(decode_values("~~~~~~~?"), Err(PolylineError::Overflow));
    assert_eq!(
        decode("~~~~~~~??", Precision::E5),
        Err(PolylineError::Overflow)
    );
    assert_eq!(decode_values("________"), Err(PolylineError::Overflow));

    // Encoding a value requiring 8 chunks (2^34 -> zigzag 2^35, 36 bits) overflows on decode.
    let mut s = String::new();
    encode_value(1_i64 << 34, &mut s);
    assert_eq!(s.len(), 8);
    assert_eq!(decode_values(&s), Err(PolylineError::Overflow));
}

#[test]
fn odd_coordinate_count_rejected() {
    assert_eq!(
        decode("?", Precision::E5),
        Err(PolylineError::OddCoordinateCount)
    );
    assert_eq!(
        decode("_p~iF~ps|U_ulL", Precision::E5),
        Err(PolylineError::OddCoordinateCount)
    );
    // Low-level decode_values succeeds on odd value counts.
    assert_eq!(decode_values("?"), Ok(vec![0]));
    assert_eq!(
        decode_values("_p~iF~ps|U_ulL"),
        Ok(vec![3_850_000, -12_020_000, 220_000])
    );
}

#[test]
fn decoded_out_of_range_coordinates_fail_closed() {
    // Encode delta (+90.0, 0.0) followed by (+0.00001, 0.0) at E5 => lat = 90.00001.
    let mut bad_lat = String::new();
    encode_value(9_000_000, &mut bad_lat);
    encode_value(0, &mut bad_lat);
    encode_value(1, &mut bad_lat);
    encode_value(0, &mut bad_lat);
    assert_eq!(
        decode(&bad_lat, Precision::E5),
        Err(PolylineError::LatOutOfRange(1))
    );

    // Encode (-0.0, -180.00001) at E5 => lon out of range at point 0.
    let mut bad_lon = String::new();
    encode_value(0, &mut bad_lon);
    encode_value(-18_000_001, &mut bad_lon);
    assert_eq!(
        decode(&bad_lon, Precision::E5),
        Err(PolylineError::LonOutOfRange(0))
    );
}

#[test]
fn large_pseudo_random_round_trip() {
    // Deterministic SplitMix64 PRNG (no external dependencies, identical on Linux/Windows).
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_unit = || -> f64 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        // Map to [-1.0, 1.0].
        let unit01 = (z >> 11) as f64 / ((1_u64 << 53) as f64);
        unit01 * 2.0 - 1.0
    };

    let points: Vec<LatLon> = (0..2_000)
        .map(|_| LatLon::new(next_unit() * 90.0, next_unit() * 180.0))
        .collect();

    for p in [Precision::E5, Precision::E6] {
        let scale = p.scale();
        let encoded = encode(&points, p).expect("large batch encodes");
        let decoded = decode(&encoded, p).expect("large batch decodes");
        assert_eq!(decoded.len(), points.len());

        for (got, orig) in decoded.iter().zip(points.iter()) {
            let expected_lat = (orig.lat * scale).round() / scale;
            let expected_lon = (orig.lon * scale).round() / scale;
            assert_approx_eq(got.lat, expected_lat, 1e-12);
            assert_approx_eq(got.lon, expected_lon, 1e-12);
        }

        // Canonical idempotence: encode(decode(s)) == s.
        assert_eq!(encode(&decoded, p).unwrap(), encoded);
    }
}

#[test]
fn rounding_half_away_from_zero() {
    // At precision 5 (1e5): +/-0.000005 -> +/-0.00001, +/-0.000015 -> +/-0.00002.
    let pts_e5 = [
        LatLon::new(0.000005, -0.000005),
        LatLon::new(0.000015, -0.000015),
        LatLon::new(1.000005, -1.000005),
    ];
    let enc_e5 = encode(&pts_e5, Precision::E5).expect("halfway E5 encodes");
    let dec_e5 = decode(&enc_e5, Precision::E5).expect("halfway E5 decodes");
    let expected_e5 = [
        LatLon::new(0.00001, -0.00001),
        LatLon::new(0.00002, -0.00002),
        LatLon::new(1.00001, -1.00001),
    ];
    for (got, want) in dec_e5.iter().zip(expected_e5.iter()) {
        assert_approx_eq(got.lat, want.lat, 1e-12);
        assert_approx_eq(got.lon, want.lon, 1e-12);
    }

    // At precision 1 (1e1): +/-0.05 -> +/-0.1, +/-0.25 -> +/-0.3 (proves half away from zero, not half-to-even).
    let p1 = Precision::new(1).unwrap();
    let pts_p1 = [
        LatLon::new(0.05, -0.05),
        LatLon::new(0.25, -0.25),
        LatLon::new(1.25, -1.25),
    ];
    let enc_p1 = encode(&pts_p1, p1).expect("halfway p1 encodes");
    let dec_p1 = decode(&enc_p1, p1).expect("halfway p1 decodes");
    let expected_p1 = [
        LatLon::new(0.1, -0.1),
        LatLon::new(0.3, -0.3),
        LatLon::new(1.3, -1.3),
    ];
    for (got, want) in dec_p1.iter().zip(expected_p1.iter()) {
        assert_approx_eq(got.lat, want.lat, 1e-12);
        assert_approx_eq(got.lon, want.lon, 1e-12);
    }
}

#[test]
fn empty_input_round_trip() {
    assert_eq!(encode(&[], Precision::E5), Ok(String::new()));
    assert_eq!(encode(&[], Precision::E6), Ok(String::new()));
    assert_eq!(decode("", Precision::E5), Ok(Vec::new()));
    assert_eq!(decode("", Precision::E6), Ok(Vec::new()));
    assert_eq!(decode_values(""), Ok(Vec::new()));
}

#[test]
fn encode_value_and_decode_values_round_trip_i32_extremes() {
    let values = [
        i64::from(i32::MIN),
        i64::from(i32::MIN) + 1,
        -1_000_000,
        -1,
        0,
        1,
        1_000_000,
        i64::from(i32::MAX) - 1,
        i64::from(i32::MAX),
        // Also test exact 7-chunk signed limits: [-(2^34), 2^34 - 1].
        -(1_i64 << 34),
        (1_i64 << 34) - 1,
    ];

    let mut encoded = String::new();
    for &v in &values {
        encode_value(v, &mut encoded);
    }

    let decoded = decode_values(&encoded).expect("i32 extremes and 7-chunk limits decode");
    assert_eq!(decoded, values);

    // Verify individual chunk counts for i32 extremes are exactly 7.
    let mut s_min = String::new();
    encode_value(i64::from(i32::MIN), &mut s_min);
    assert_eq!(s_min.len(), 7);
    assert_eq!(decode_values(&s_min), Ok(vec![i64::from(i32::MIN)]));

    let mut s_max = String::new();
    encode_value(i64::from(i32::MAX), &mut s_max);
    assert_eq!(s_max.len(), 7);
    assert_eq!(decode_values(&s_max), Ok(vec![i64::from(i32::MAX)]));
}

#[test]
fn repeated_identical_points_encode_zero_deltas() {
    let p = LatLon::new(38.5, -120.2);
    let pts = [p, p, p, p];
    let encoded = encode(&pts, Precision::E5).expect("repeated points encode");
    assert_eq!(encoded, "_p~iF~ps|U??????");

    let decoded = decode(&encoded, Precision::E5).expect("repeated points decode");
    assert_eq!(decoded.len(), 4);
    for pt in decoded {
        assert_approx_eq(pt.lat, p.lat, 1e-12);
        assert_approx_eq(pt.lon, p.lon, 1e-12);
    }
}

#[test]
fn overlong_non_canonical_input_decodes_and_reencodes_canonically() {
    // "_?" is a 2-chunk overlong encoding of 0; "_?_?" decodes to (0.0, 0.0).
    let decoded = decode("_?_?", Precision::E5).expect("overlong zero decodes");
    assert_eq!(decoded, vec![LatLon::new(0.0, 0.0)]);
    assert_eq!(encode(&decoded, Precision::E5).unwrap(), "??");
}

#[test]
fn error_display_and_std_error_impl() {
    let errors = [
        PolylineError::NonFinite(0),
        PolylineError::LatOutOfRange(1),
        PolylineError::LonOutOfRange(2),
        PolylineError::BadPrecision,
        PolylineError::InvalidChar(3),
        PolylineError::Truncated,
        PolylineError::Overflow,
        PolylineError::OddCoordinateCount,
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty(), "empty Display for {err:?}");
        let dyn_err: &dyn std::error::Error = &err;
        assert!(dyn_err.source().is_none());
    }
}
