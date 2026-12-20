use audio_device::sample_convert::{
    ClipPolicy, ConvertError, SampleFormat, bytes_per_sample, decode_to_f32, deinterleave,
    encode_from_f32, interleave, peak_dbfs,
};

const ALL_FORMATS: [SampleFormat; 5] = [
    SampleFormat::I16,
    SampleFormat::I24Packed,
    SampleFormat::I24In32,
    SampleFormat::I32,
    SampleFormat::F32,
];

fn i16_bytes(values: &[i16]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn i32_bytes(values: &[i32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn i24_packed_bytes(values: &[i32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|v| v.to_le_bytes()[..3].to_vec())
        .collect()
}

#[test]
fn bytes_per_sample_matches_formats() {
    assert_eq!(bytes_per_sample(SampleFormat::I16), 2);
    assert_eq!(bytes_per_sample(SampleFormat::I24Packed), 3);
    assert_eq!(bytes_per_sample(SampleFormat::I24In32), 4);
    assert_eq!(bytes_per_sample(SampleFormat::I32), 4);
    assert_eq!(bytes_per_sample(SampleFormat::F32), 4);
}

#[test]
fn i16_known_values_decode() {
    let decoded = decode_to_f32(SampleFormat::I16, &i16_bytes(&[0, -32768, 32767, 16384])).unwrap();
    assert_eq!(decoded, vec![0.0, -1.0, 32767.0 / 32768.0, 0.5]);
}

#[test]
fn i16_known_values_encode() {
    let encoded = encode_from_f32(
        SampleFormat::I16,
        &[0.0, -1.0, 32767.0 / 32768.0, 0.5],
        ClipPolicy::Reject,
    )
    .unwrap();
    assert_eq!(encoded, i16_bytes(&[0, -32768, 32767, 16384]));
}

#[test]
fn i16_all_values_round_trip_bit_exact() {
    let all: Vec<i16> = (i16::MIN..=i16::MAX).collect();
    assert_eq!(all.len(), 65_536);
    let bytes = i16_bytes(&all);
    let decoded = decode_to_f32(SampleFormat::I16, &bytes).unwrap();
    let reencoded = encode_from_f32(SampleFormat::I16, &decoded, ClipPolicy::Reject).unwrap();
    assert_eq!(reencoded, bytes);
}

#[test]
fn i24_packed_sign_extension() {
    let bytes = [
        0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x80, 0xFF, 0xFF, 0x7F, 0x01, 0x00, 0x00,
    ];
    let decoded = decode_to_f32(SampleFormat::I24Packed, &bytes).unwrap();
    assert_eq!(
        decoded,
        vec![
            -1.0 / 8_388_608.0,
            -1.0,
            8_388_607.0 / 8_388_608.0,
            1.0 / 8_388_608.0
        ]
    );
}

#[test]
fn i24_in_32_sign_extension_ignores_upper_byte() {
    // -1 in the low 24 bits with a zero upper byte, and +1 with a garbage upper byte.
    let bytes = [
        0xFF, 0xFF, 0xFF, 0x00, 0x01, 0x00, 0x00, 0xAB, 0x00, 0x00, 0x80, 0x00,
    ];
    let decoded = decode_to_f32(SampleFormat::I24In32, &bytes).unwrap();
    assert_eq!(decoded, vec![-1.0 / 8_388_608.0, 1.0 / 8_388_608.0, -1.0]);
}

#[test]
fn i24_in_32_encode_writes_sign_extended_word() {
    let encoded = encode_from_f32(
        SampleFormat::I24In32,
        &[-1.0 / 8_388_608.0, -1.0],
        ClipPolicy::Reject,
    )
    .unwrap();
    assert_eq!(encoded, i32_bytes(&[-1, -8_388_608]));
}

#[test]
fn i24_round_trip_sweep_both_layouts() {
    let mut values: Vec<i32> = (-8_388_608..=8_388_607).step_by(997).collect();
    values.extend([-8_388_608, -1, 0, 1, 8_388_607]);
    let packed = i24_packed_bytes(&values);
    let decoded = decode_to_f32(SampleFormat::I24Packed, &packed).unwrap();
    assert_eq!(
        encode_from_f32(SampleFormat::I24Packed, &decoded, ClipPolicy::Reject).unwrap(),
        packed
    );

    let words = i32_bytes(&values);
    let decoded = decode_to_f32(SampleFormat::I24In32, &words).unwrap();
    assert_eq!(
        encode_from_f32(SampleFormat::I24In32, &decoded, ClipPolicy::Reject).unwrap(),
        words
    );
}

#[test]
fn i32_extremes() {
    let decoded = decode_to_f32(SampleFormat::I32, &i32_bytes(&[i32::MIN, 0, i32::MAX])).unwrap();
    assert_eq!(decoded[0], -1.0);
    assert_eq!(decoded[1], 0.0);
    assert_eq!(decoded[2], 1.0);
    let encoded =
        encode_from_f32(SampleFormat::I32, &[-1.0, 0.0, 1.0], ClipPolicy::Reject).unwrap();
    assert_eq!(encoded, i32_bytes(&[i32::MIN, 0, i32::MAX]));
}

#[test]
fn f32_pass_through_bit_exact() {
    let samples = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        0.25,
        f32::MIN_POSITIVE,
        1.0e-40,
        -0.333_333_34,
    ];
    let bytes = encode_from_f32(SampleFormat::F32, &samples, ClipPolicy::Reject).unwrap();
    let expected: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    assert_eq!(bytes, expected);
    let decoded = decode_to_f32(SampleFormat::F32, &bytes).unwrap();
    let in_bits: Vec<u32> = samples.iter().map(|s| s.to_bits()).collect();
    let out_bits: Vec<u32> = decoded.iter().map(|s| s.to_bits()).collect();
    assert_eq!(in_bits, out_bits);
}

#[test]
fn plus_one_maps_to_max() {
    assert_eq!(
        encode_from_f32(SampleFormat::I16, &[1.0], ClipPolicy::Reject).unwrap(),
        i16_bytes(&[i16::MAX])
    );
    assert_eq!(
        encode_from_f32(SampleFormat::I24Packed, &[1.0], ClipPolicy::Reject).unwrap(),
        i24_packed_bytes(&[8_388_607])
    );
    assert_eq!(
        encode_from_f32(SampleFormat::I24In32, &[1.0], ClipPolicy::Reject).unwrap(),
        i32_bytes(&[8_388_607])
    );
    assert_eq!(
        encode_from_f32(SampleFormat::I32, &[1.0], ClipPolicy::Reject).unwrap(),
        i32_bytes(&[i32::MAX])
    );
}

#[test]
fn minus_one_maps_to_min() {
    assert_eq!(
        encode_from_f32(SampleFormat::I16, &[-1.0], ClipPolicy::Reject).unwrap(),
        i16_bytes(&[i16::MIN])
    );
    assert_eq!(
        encode_from_f32(SampleFormat::I24Packed, &[-1.0], ClipPolicy::Reject).unwrap(),
        i24_packed_bytes(&[-8_388_608])
    );
    assert_eq!(
        encode_from_f32(SampleFormat::I32, &[-1.0], ClipPolicy::Reject).unwrap(),
        i32_bytes(&[i32::MIN])
    );
}

#[test]
fn clamp_policy_clamps_overs() {
    assert_eq!(
        encode_from_f32(SampleFormat::I16, &[1.5, -1.5], ClipPolicy::Clamp).unwrap(),
        i16_bytes(&[i16::MAX, i16::MIN])
    );
    assert_eq!(
        encode_from_f32(SampleFormat::I32, &[1.5, -1.5], ClipPolicy::Clamp).unwrap(),
        i32_bytes(&[i32::MAX, i32::MIN])
    );
    let f = encode_from_f32(SampleFormat::F32, &[1.5, -1.5], ClipPolicy::Clamp).unwrap();
    assert_eq!(
        decode_to_f32(SampleFormat::F32, &f).unwrap(),
        vec![1.0, -1.0]
    );
}

#[test]
fn reject_policy_reports_out_of_range_index() {
    for fmt in ALL_FORMATS {
        assert_eq!(
            encode_from_f32(fmt, &[0.0, 1.0, 1.5], ClipPolicy::Reject),
            Err(ConvertError::OutOfRange(2))
        );
        assert_eq!(
            encode_from_f32(fmt, &[-1.000_001], ClipPolicy::Reject),
            Err(ConvertError::OutOfRange(0))
        );
    }
}

#[test]
fn non_finite_errors_with_index_under_both_policies() {
    for fmt in ALL_FORMATS {
        for clip in [ClipPolicy::Clamp, ClipPolicy::Reject] {
            assert_eq!(
                encode_from_f32(fmt, &[0.0, 0.5, f32::NAN], clip),
                Err(ConvertError::NonFinite(2))
            );
            assert_eq!(
                encode_from_f32(fmt, &[f32::INFINITY], clip),
                Err(ConvertError::NonFinite(0))
            );
            assert_eq!(
                encode_from_f32(fmt, &[0.1, f32::NEG_INFINITY], clip),
                Err(ConvertError::NonFinite(1))
            );
        }
    }
}

#[test]
fn non_finite_error_precedes_later_out_of_range() {
    assert_eq!(
        encode_from_f32(SampleFormat::I16, &[f32::NAN, 2.0], ClipPolicy::Reject),
        Err(ConvertError::NonFinite(0))
    );
    assert_eq!(
        encode_from_f32(SampleFormat::I16, &[2.0, f32::NAN], ClipPolicy::Reject),
        Err(ConvertError::OutOfRange(0))
    );
}

#[test]
fn f32_decode_rejects_non_finite_bytes() {
    let mut bytes = 0.5_f32.to_le_bytes().to_vec();
    bytes.extend(f32::NAN.to_le_bytes());
    assert_eq!(
        decode_to_f32(SampleFormat::F32, &bytes),
        Err(ConvertError::NonFinite(1))
    );
}

#[test]
fn length_not_multiple_errors() {
    assert_eq!(
        decode_to_f32(SampleFormat::I16, &[0; 3]),
        Err(ConvertError::LengthNotMultiple)
    );
    assert_eq!(
        decode_to_f32(SampleFormat::I24Packed, &[0; 4]),
        Err(ConvertError::LengthNotMultiple)
    );
    assert_eq!(
        decode_to_f32(SampleFormat::I24In32, &[0; 6]),
        Err(ConvertError::LengthNotMultiple)
    );
    assert_eq!(
        decode_to_f32(SampleFormat::I32, &[0; 1]),
        Err(ConvertError::LengthNotMultiple)
    );
    assert_eq!(
        decode_to_f32(SampleFormat::F32, &[0; 7]),
        Err(ConvertError::LengthNotMultiple)
    );
}

#[test]
fn interleave_deinterleave_round_trip() {
    let left = [0.1, 0.2, 0.3];
    let right = [-0.1, -0.2, -0.3];
    let center = [1.0, 0.0, -1.0];
    let inter = interleave(&[&left, &right, &center]).unwrap();
    assert_eq!(inter, vec![0.1, -0.1, 1.0, 0.2, -0.2, 0.0, 0.3, -0.3, -1.0]);
    let planes = deinterleave(&inter, 3).unwrap();
    assert_eq!(planes, vec![left.to_vec(), right.to_vec(), center.to_vec()]);
}

#[test]
fn ragged_planes_error() {
    let a = [0.0, 0.0];
    let b = [0.0];
    assert_eq!(interleave(&[&a, &b]), Err(ConvertError::BufferSizeMismatch));
}

#[test]
fn zero_channels_error() {
    assert_eq!(interleave(&[]), Err(ConvertError::ZeroChannels));
    assert_eq!(
        deinterleave(&[0.0, 1.0], 0),
        Err(ConvertError::ZeroChannels)
    );
    assert_eq!(deinterleave(&[], 0), Err(ConvertError::ZeroChannels));
}

#[test]
fn deinterleave_partial_frame_errors() {
    assert_eq!(
        deinterleave(&[0.0; 5], 2),
        Err(ConvertError::LengthNotMultiple)
    );
}

#[test]
fn rounding_is_half_away_from_zero() {
    let half = 0.5 / 32_768.0;
    let samples = [half, -half, 3.0 * half, -3.0 * half, 0.49 / 32_768.0];
    let encoded = encode_from_f32(SampleFormat::I16, &samples, ClipPolicy::Reject).unwrap();
    assert_eq!(encoded, i16_bytes(&[1, -1, 2, -2, 0]));

    let half24 = 0.5 / 8_388_608.0;
    let encoded = encode_from_f32(
        SampleFormat::I24Packed,
        &[half24, -half24],
        ClipPolicy::Reject,
    )
    .unwrap();
    assert_eq!(encoded, i24_packed_bytes(&[1, -1]));
}

#[test]
fn peak_dbfs_full_scale_sine_is_zero_db() {
    let n = 48_000;
    let sine: Vec<f32> = (0..n)
        .map(|i| (2.0 * std::f64::consts::PI * 1_000.0 * f64::from(i) / 48_000.0).sin() as f32)
        .collect();
    let db = peak_dbfs(&sine).unwrap();
    assert!(db.abs() < 1.0e-3, "peak {db} dBFS");
}

#[test]
fn peak_dbfs_half_scale_is_minus_six() {
    let db = peak_dbfs(&[0.25, -0.5, 0.1]).unwrap();
    assert!((db - 20.0 * 0.5_f64.log10()).abs() < 1.0e-12);
}

#[test]
fn peak_dbfs_silence_is_negative_infinity() {
    assert_eq!(peak_dbfs(&[0.0; 64]).unwrap(), f64::NEG_INFINITY);
    assert_eq!(peak_dbfs(&[-0.0, 0.0]).unwrap(), f64::NEG_INFINITY);
}

#[test]
fn peak_dbfs_rejects_non_finite() {
    assert_eq!(peak_dbfs(&[0.5, f32::NAN]), Err(ConvertError::NonFinite(1)));
}

#[test]
fn empty_input_is_handled() {
    for fmt in ALL_FORMATS {
        assert_eq!(decode_to_f32(fmt, &[]).unwrap(), Vec::<f32>::new());
        assert_eq!(
            encode_from_f32(fmt, &[], ClipPolicy::Reject).unwrap(),
            Vec::<u8>::new()
        );
    }
    let empty: [f32; 0] = [];
    assert_eq!(interleave(&[&empty, &empty]).unwrap(), Vec::<f32>::new());
    assert_eq!(
        deinterleave(&[], 2).unwrap(),
        vec![Vec::<f32>::new(), Vec::new()]
    );
    assert_eq!(peak_dbfs(&[]).unwrap(), f64::NEG_INFINITY);
}

#[test]
fn error_display_names_index() {
    assert_eq!(
        ConvertError::NonFinite(7).to_string(),
        "sample 7 is NaN or infinite"
    );
    assert_eq!(
        ConvertError::OutOfRange(3).to_string(),
        "sample 3 is outside [-1.0, 1.0]"
    );
}
