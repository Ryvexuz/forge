use foundation::base64_codec::{
    Alphabet, Base64Error, Padding, decode, decoded_len_estimate, encode, encoded_len,
};

const RFC4648_VECTORS: &[(&[u8], &str, &str)] = &[
    (b"", "", ""),
    (b"f", "Zg==", "Zg"),
    (b"fo", "Zm8=", "Zm8"),
    (b"foo", "Zm9v", "Zm9v"),
    (b"foob", "Zm9vYg==", "Zm9vYg"),
    (b"fooba", "Zm9vYmE=", "Zm9vYmE"),
    (b"foobar", "Zm9vYmFy", "Zm9vYmFy"),
];

fn lcg_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        out.push((state >> 32) as u8);
    }
    out
}

#[test]
fn encode_rfc4648_padded() {
    for &(input, padded, _) in RFC4648_VECTORS {
        assert_eq!(encode(input, Alphabet::Standard, true), padded);
        assert_eq!(encode(input, Alphabet::UrlSafe, true), padded);
    }
}

#[test]
fn encode_rfc4648_unpadded() {
    for &(input, _, unpadded) in RFC4648_VECTORS {
        assert_eq!(encode(input, Alphabet::Standard, false), unpadded);
        assert_eq!(encode(input, Alphabet::UrlSafe, false), unpadded);
    }
}

#[test]
fn decode_rfc4648_padded_required_and_optional() {
    for &(expected, padded, _) in RFC4648_VECTORS {
        for alphabet in [Alphabet::Standard, Alphabet::UrlSafe] {
            for padding in [Padding::Required, Padding::Optional] {
                assert_eq!(decode(padded, alphabet, padding).unwrap(), expected);
            }
        }
    }
}

#[test]
fn decode_rfc4648_unpadded_omit_and_optional() {
    for &(expected, _, unpadded) in RFC4648_VECTORS {
        for alphabet in [Alphabet::Standard, Alphabet::UrlSafe] {
            for padding in [Padding::Omit, Padding::Optional] {
                assert_eq!(decode(unpadded, alphabet, padding).unwrap(), expected);
            }
        }
    }
}

#[test]
fn alphabet_specific_encoding_fb_ff() {
    let input = [0xfb, 0xff];
    assert_eq!(encode(&input, Alphabet::UrlSafe, false), "-_8");
    assert_eq!(encode(&input, Alphabet::UrlSafe, true), "-_8=");
    assert_eq!(encode(&input, Alphabet::Standard, false), "+/8");
    assert_eq!(encode(&input, Alphabet::Standard, true), "+/8=");
}

#[test]
fn alphabet_specific_decoding_fb_ff() {
    let expected = vec![0xfb, 0xff];
    assert_eq!(
        decode("-_8", Alphabet::UrlSafe, Padding::Omit).unwrap(),
        expected
    );
    assert_eq!(
        decode("-_8=", Alphabet::UrlSafe, Padding::Required).unwrap(),
        expected
    );
    assert_eq!(
        decode("+/8", Alphabet::Standard, Padding::Omit).unwrap(),
        expected
    );
    assert_eq!(
        decode("+/8=", Alphabet::Standard, Padding::Required).unwrap(),
        expected
    );
}

#[test]
fn mixed_alphabet_rejected_in_standard() {
    assert_eq!(
        decode("-_8=", Alphabet::Standard, Padding::Required),
        Err(Base64Error::InvalidByte {
            index: 0,
            byte: b'-',
        })
    );
    assert_eq!(
        decode("A_8=", Alphabet::Standard, Padding::Required),
        Err(Base64Error::InvalidByte {
            index: 1,
            byte: b'_',
        })
    );
    assert_eq!(
        decode("Zm9v-_8=", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidByte {
            index: 4,
            byte: b'-',
        })
    );
}

#[test]
fn mixed_alphabet_rejected_in_url_safe() {
    assert_eq!(
        decode("+/8=", Alphabet::UrlSafe, Padding::Required),
        Err(Base64Error::InvalidByte {
            index: 0,
            byte: b'+',
        })
    );
    assert_eq!(
        decode("A/8=", Alphabet::UrlSafe, Padding::Required),
        Err(Base64Error::InvalidByte {
            index: 1,
            byte: b'/',
        })
    );
    assert_eq!(
        decode("Zm9v+/8=", Alphabet::UrlSafe, Padding::Optional),
        Err(Base64Error::InvalidByte {
            index: 4,
            byte: b'+',
        })
    );
}

#[test]
fn round_trip_all_256_single_bytes() {
    for b in 0u8..=255 {
        let input = [b];
        for alphabet in [Alphabet::Standard, Alphabet::UrlSafe] {
            let enc_pad = encode(&input, alphabet, true);
            assert_eq!(enc_pad.len(), 4);
            assert_eq!(
                decode(&enc_pad, alphabet, Padding::Required).unwrap(),
                input
            );
            assert_eq!(
                decode(&enc_pad, alphabet, Padding::Optional).unwrap(),
                input
            );

            let enc_unpad = encode(&input, alphabet, false);
            assert_eq!(enc_unpad.len(), 2);
            assert_eq!(decode(&enc_unpad, alphabet, Padding::Omit).unwrap(), input);
            assert_eq!(
                decode(&enc_unpad, alphabet, Padding::Optional).unwrap(),
                input
            );
        }
    }
}

#[test]
fn round_trip_lcg_buffers_0_to_64() {
    for len in 0..=64 {
        let data = lcg_bytes(len, 0x1234_5678_9ABC_DEF0 ^ (len as u64));
        for alphabet in [Alphabet::Standard, Alphabet::UrlSafe] {
            let padded = encode(&data, alphabet, true);
            assert_eq!(decode(&padded, alphabet, Padding::Required).unwrap(), data);
            assert_eq!(decode(&padded, alphabet, Padding::Optional).unwrap(), data);

            let unpadded = encode(&data, alphabet, false);
            assert_eq!(decode(&unpadded, alphabet, Padding::Omit).unwrap(), data);
            assert_eq!(
                decode(&unpadded, alphabet, Padding::Optional).unwrap(),
                data
            );
        }
    }
}

#[test]
fn encoded_len_matches_actual_length() {
    for len in 0..=128 {
        let data = lcg_bytes(len, len as u64 + 1);
        for pad in [true, false] {
            let expected = encode(&data, Alphabet::Standard, pad).len();
            assert_eq!(encoded_len(len, pad), Some(expected));
        }
    }
}

#[test]
fn encoded_len_overflow_and_boundaries() {
    assert_eq!(encoded_len(0, true), Some(0));
    assert_eq!(encoded_len(0, false), Some(0));
    assert_eq!(encoded_len(usize::MAX, true), None);
    assert_eq!(encoded_len(usize::MAX, false), None);
    assert_eq!(encoded_len(usize::MAX - 1, true), None);
    assert_eq!(encoded_len(usize::MAX - 1, false), None);

    let max_full_groups = usize::MAX / 4;
    let max_aligned_input = max_full_groups * 3;
    assert_eq!(
        encoded_len(max_aligned_input, true),
        Some(max_full_groups * 4)
    );
    assert_eq!(
        encoded_len(max_aligned_input, false),
        Some(max_full_groups * 4)
    );
    assert_eq!(encoded_len(max_aligned_input + 1, true), None);
    assert_eq!(
        encoded_len(max_aligned_input + 1, false),
        Some(max_full_groups * 4 + 2)
    );
    assert_eq!(
        encoded_len(max_aligned_input + 2, false),
        Some(max_full_groups * 4 + 3)
    );
    assert_eq!(encoded_len(max_aligned_input + 3, false), None);
}

#[test]
fn decoded_len_estimate_bounds_and_no_overflow() {
    for len in 0..=128 {
        let data = lcg_bytes(len, 0xCAFE_BABE + len as u64);
        let padded = encode(&data, Alphabet::Standard, true);
        let unpadded = encode(&data, Alphabet::Standard, false);
        assert!(decoded_len_estimate(padded.len()) >= data.len());
        assert_eq!(decoded_len_estimate(unpadded.len()), data.len());
    }
    assert_eq!(decoded_len_estimate(0), 0);
    assert_eq!(decoded_len_estimate(1), 0);
    assert_eq!(decoded_len_estimate(usize::MAX), (usize::MAX / 4) * 3 + 2);
}

#[test]
fn length_1_mod_4_always_rejected() {
    for input in ["A", "Zm9vA", "Zm9vYmFyA", "="] {
        for alphabet in [Alphabet::Standard, Alphabet::UrlSafe] {
            for padding in [Padding::Required, Padding::Omit, Padding::Optional] {
                assert_eq!(
                    decode(input, alphabet, padding),
                    Err(Base64Error::InvalidLength { len: input.len() })
                );
            }
        }
    }
}

#[test]
fn padding_in_middle_rejected() {
    assert_eq!(
        decode("Zg==Zm9v", Alphabet::Standard, Padding::Required),
        Err(Base64Error::InvalidPadding { index: 2 })
    );
    assert_eq!(
        decode("Z=9v", Alphabet::Standard, Padding::Required),
        Err(Base64Error::InvalidPadding { index: 1 })
    );
    assert_eq!(
        decode("Zm=v", Alphabet::Standard, Padding::Required),
        Err(Base64Error::InvalidPadding { index: 2 })
    );
    assert_eq!(
        decode("====", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidPadding { index: 0 })
    );
    assert_eq!(
        decode("A===", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidPadding { index: 1 })
    );
    assert_eq!(
        decode("Zm8=Zg==", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidPadding { index: 3 })
    );
}

#[test]
fn triple_equals_rejected() {
    assert_eq!(
        decode("===", Alphabet::Standard, Padding::Required),
        Err(Base64Error::InvalidLength { len: 3 })
    );
    assert_eq!(
        decode("===", Alphabet::Standard, Padding::Omit),
        Err(Base64Error::InvalidPadding { index: 0 })
    );
    assert_eq!(
        decode("===", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidPadding { index: 0 })
    );
}

#[test]
fn padding_required_rejects_unpadded_non_multiple_of_4() {
    for input in ["Zg", "Zm8", "Zm9vYg", "Zm9vYmE"] {
        assert_eq!(
            decode(input, Alphabet::Standard, Padding::Required),
            Err(Base64Error::InvalidLength { len: input.len() })
        );
    }
}

#[test]
fn padding_omit_rejects_any_padding() {
    assert_eq!(
        decode("Zg==", Alphabet::Standard, Padding::Omit),
        Err(Base64Error::InvalidPadding { index: 2 })
    );
    assert_eq!(
        decode("Zm8=", Alphabet::Standard, Padding::Omit),
        Err(Base64Error::InvalidPadding { index: 3 })
    );
    assert_eq!(
        decode("Zm9vYg==", Alphabet::Standard, Padding::Omit),
        Err(Base64Error::InvalidPadding { index: 6 })
    );
    assert_eq!(
        decode("Zm9vYmE=", Alphabet::Standard, Padding::Omit),
        Err(Base64Error::InvalidPadding { index: 7 })
    );
}

#[test]
fn padding_optional_rejects_partial_or_malformed_padding() {
    assert_eq!(
        decode("Zg=", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidPadding { index: 2 })
    );
    assert_eq!(
        decode("Z=", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidPadding { index: 1 })
    );
    assert_eq!(
        decode("==", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidPadding { index: 0 })
    );
    assert_eq!(
        decode("AA=!", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidPadding { index: 2 })
    );
}

#[test]
fn non_canonical_trailing_bits_rejected_padded() {
    assert_eq!(
        decode("Zh==", Alphabet::Standard, Padding::Required),
        Err(Base64Error::NonCanonicalTrailingBits { index: 1 })
    );
    assert_eq!(
        decode("Zh==", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::NonCanonicalTrailingBits { index: 1 })
    );
    assert_eq!(
        decode("Zm9=", Alphabet::Standard, Padding::Required),
        Err(Base64Error::NonCanonicalTrailingBits { index: 2 })
    );
    assert_eq!(
        decode("Zm9vYh==", Alphabet::Standard, Padding::Required),
        Err(Base64Error::NonCanonicalTrailingBits { index: 5 })
    );
    assert_eq!(
        decode("Zm9vYmF=", Alphabet::Standard, Padding::Required),
        Err(Base64Error::NonCanonicalTrailingBits { index: 6 })
    );
}

#[test]
fn non_canonical_trailing_bits_rejected_unpadded() {
    for padding in [Padding::Omit, Padding::Optional] {
        assert_eq!(
            decode("Zh", Alphabet::Standard, padding),
            Err(Base64Error::NonCanonicalTrailingBits { index: 1 })
        );
        assert_eq!(
            decode("Zm9", Alphabet::Standard, padding),
            Err(Base64Error::NonCanonicalTrailingBits { index: 2 })
        );
        assert_eq!(
            decode("Zm9vZh", Alphabet::UrlSafe, padding),
            Err(Base64Error::NonCanonicalTrailingBits { index: 5 })
        );
    }
}

#[test]
fn whitespace_rejected_with_exact_index() {
    let cases = [
        (" Zm9", 0, b' '),
        ("Zm 9", 2, b' '),
        ("Zm9 ", 3, b' '),
        ("Zm\t9", 2, b'\t'),
        ("Zm\r9", 2, b'\r'),
        ("Zm\n9", 2, b'\n'),
        ("Zm9v\nAAA", 4, b'\n'),
    ];
    for (input, index, byte) in cases {
        assert_eq!(
            decode(input, Alphabet::Standard, Padding::Required),
            Err(Base64Error::InvalidByte { index, byte }),
            "failed for input {input:?}"
        );
    }
}

#[test]
fn non_ascii_bytes_rejected_with_exact_index() {
    assert_eq!(
        decode("é", Alphabet::Standard, Padding::Optional),
        Err(Base64Error::InvalidByte {
            index: 0,
            byte: 0xC3,
        })
    );
    assert_eq!(
        decode("Zmé", Alphabet::Standard, Padding::Required),
        Err(Base64Error::InvalidByte {
            index: 2,
            byte: 0xC3,
        })
    );
    assert_eq!(
        decode("Zm9v€A", Alphabet::UrlSafe, Padding::Omit),
        Err(Base64Error::InvalidByte {
            index: 4,
            byte: 0xE2,
        })
    );
}

#[test]
fn empty_input_decodes_to_empty_all_modes() {
    for alphabet in [Alphabet::Standard, Alphabet::UrlSafe] {
        for padding in [Padding::Required, Padding::Omit, Padding::Optional] {
            assert_eq!(decode("", alphabet, padding), Ok(Vec::new()));
        }
    }
}

#[test]
fn encode_and_decode_are_deterministic() {
    let data = lcg_bytes(100, 0xDEAD_BEEF_CAFE_0001);
    let first_std = encode(&data, Alphabet::Standard, true);
    let second_std = encode(&data, Alphabet::Standard, true);
    assert_eq!(first_std, second_std);

    let first_url = encode(&data, Alphabet::UrlSafe, false);
    let second_url = encode(&data, Alphabet::UrlSafe, false);
    assert_eq!(first_url, second_url);

    assert_eq!(
        decode(&first_std, Alphabet::Standard, Padding::Required),
        decode(&second_std, Alphabet::Standard, Padding::Required)
    );
    assert_eq!(
        decode(&first_url, Alphabet::UrlSafe, Padding::Omit),
        decode(&second_url, Alphabet::UrlSafe, Padding::Omit)
    );
}

#[test]
fn error_display_and_std_error_impl() {
    let errors: [Base64Error; 4] = [
        Base64Error::InvalidByte {
            index: 3,
            byte: b' ',
        },
        Base64Error::InvalidLength { len: 5 },
        Base64Error::InvalidPadding { index: 2 },
        Base64Error::NonCanonicalTrailingBits { index: 1 },
    ];
    for err in errors {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
}
