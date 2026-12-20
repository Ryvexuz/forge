use std::collections::BTreeSet;

use reflect::crc32::{Crc32, Crc32Kind, checksum, combine, table, verify};

const IEEE_POLY: u32 = 0xEDB8_8320;
const CASTAGNOLI_POLY: u32 = 0x82F6_3B78;

const IEEE_TABLE_CONST: [u32; 256] = table(Crc32Kind::Ieee);
const CASTAGNOLI_TABLE_CONST: [u32; 256] = table(Crc32Kind::Castagnoli);

const BOTH_KINDS: [Crc32Kind; 2] = [Crc32Kind::Ieee, Crc32Kind::Castagnoli];

/// Deterministic 64-bit LCG (Knuth MMIX constants) for cross-platform reproducible data.
struct Lcg(u64);

impl Lcg {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn next_byte(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }

    fn fill_bytes(&mut self, buf: &mut [u8]) {
        for slot in buf {
            *slot = self.next_byte();
        }
    }
}

/// Independent naive bit-by-bit reflected CRC-32 reference.
fn reference_crc32_bitwise(poly: u32, bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ poly;
            } else {
                crc >>= 1;
            }
        }
    }
    crc ^ 0xFFFF_FFFF
}

fn poly_for(kind: Crc32Kind) -> u32 {
    match kind {
        Crc32Kind::Ieee => IEEE_POLY,
        Crc32Kind::Castagnoli => CASTAGNOLI_POLY,
    }
}

#[test]
fn ieee_check_value_123456789() {
    assert_eq!(checksum(Crc32Kind::Ieee, b"123456789"), 0xCBF4_3926);
}

#[test]
fn castagnoli_check_value_123456789() {
    assert_eq!(checksum(Crc32Kind::Castagnoli, b"123456789"), 0xE306_9283);
}

#[test]
fn empty_input_is_zero_for_both_kinds() {
    for kind in BOTH_KINDS {
        assert_eq!(checksum(kind, &[]), 0x0000_0000);
        let hasher = Crc32::new(kind);
        assert_eq!(hasher.finalize(), 0x0000_0000);
    }
}

#[test]
fn single_zero_byte_golden() {
    assert_eq!(checksum(Crc32Kind::Ieee, &[0x00]), 0xD202_EF8D);
    assert_eq!(checksum(Crc32Kind::Castagnoli, &[0x00]), 0x527D_5351);
}

#[test]
fn single_byte_a_golden() {
    assert_eq!(checksum(Crc32Kind::Ieee, b"a"), 0xE8B7_BE43);
    assert_eq!(checksum(Crc32Kind::Castagnoli, b"a"), 0xC1D0_4330);
}

#[test]
fn castagnoli_rfc3720_all_zero_32_bytes() {
    let data = [0x00u8; 32];
    assert_eq!(checksum(Crc32Kind::Castagnoli, &data), 0x8A91_36AA);
}

#[test]
fn castagnoli_rfc3720_all_ff_32_bytes() {
    let data = [0xFFu8; 32];
    assert_eq!(checksum(Crc32Kind::Castagnoli, &data), 0x62A8_AB43);
}

#[test]
fn castagnoli_rfc3720_ascending_and_descending_32_bytes() {
    let mut asc = [0u8; 32];
    let mut desc = [0u8; 32];
    for i in 0..32 {
        asc[i] = i as u8;
        desc[i] = (31 - i) as u8;
    }
    assert_eq!(checksum(Crc32Kind::Castagnoli, &asc), 0x46DD_794E);
    assert_eq!(checksum(Crc32Kind::Castagnoli, &desc), 0x113F_DB5C);
}

#[test]
fn ieee_table_entries_const_and_values() {
    assert_eq!(IEEE_TABLE_CONST[0], 0x0000_0000);
    assert_eq!(IEEE_TABLE_CONST[1], 0x7707_3096);
    assert_eq!(IEEE_TABLE_CONST[255], 0x2D02_EF8D);
    assert_eq!(table(Crc32Kind::Ieee), IEEE_TABLE_CONST);
}

#[test]
fn castagnoli_table_entries_const_and_values() {
    assert_eq!(CASTAGNOLI_TABLE_CONST[0], 0x0000_0000);
    assert_eq!(CASTAGNOLI_TABLE_CONST[1], 0xF26B_8303);
    assert_eq!(CASTAGNOLI_TABLE_CONST[255], 0xAD7D_5351);
    assert_eq!(table(Crc32Kind::Castagnoli), CASTAGNOLI_TABLE_CONST);
}

#[test]
fn tables_match_bit_by_bit_reference_for_all_256_entries() {
    for kind in BOTH_KINDS {
        let poly = poly_for(kind);
        let tbl = table(kind);
        for (idx, &entry) in tbl.iter().enumerate() {
            let mut crc = idx as u32;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ poly;
                } else {
                    crc >>= 1;
                }
            }
            assert_eq!(entry, crc, "table[{idx}] mismatch for {kind:?}");
        }
    }
}

#[test]
fn streaming_every_split_point_64_bytes_ieee() {
    let mut buf = [0u8; 64];
    let mut rng = Lcg::new(0xA1B2_C3D4_E5F6_0718);
    rng.fill_bytes(&mut buf);

    let expected = checksum(Crc32Kind::Ieee, &buf);
    assert_eq!(expected, reference_crc32_bitwise(IEEE_POLY, &buf));

    for split in 0..=buf.len() {
        let (head, tail) = buf.split_at(split);
        let mut hasher = Crc32::new(Crc32Kind::Ieee);
        hasher.update(head);
        hasher.update(tail);
        assert_eq!(hasher.finalize(), expected, "split={split}");
    }
}

#[test]
fn streaming_every_split_point_64_bytes_castagnoli() {
    let mut buf = [0u8; 64];
    let mut rng = Lcg::new(0x1807_F6E5_D4C3_B2A1);
    rng.fill_bytes(&mut buf);

    let expected = checksum(Crc32Kind::Castagnoli, &buf);
    assert_eq!(expected, reference_crc32_bitwise(CASTAGNOLI_POLY, &buf));

    for split in 0..=buf.len() {
        let (head, tail) = buf.split_at(split);
        let mut hasher = Crc32::new(Crc32Kind::Castagnoli);
        hasher.update(head);
        hasher.update(tail);
        assert_eq!(hasher.finalize(), expected, "split={split}");
    }
}

#[test]
fn byte_at_a_time_streaming_equals_one_shot() {
    let mut buf = vec![0u8; 512];
    let mut rng = Lcg::new(0xDEAD_BEEF_CAFE_BABE);
    rng.fill_bytes(&mut buf);

    for kind in BOTH_KINDS {
        let expected = checksum(kind, &buf);
        let mut hasher = Crc32::new(kind);
        for &byte in &buf {
            hasher.update(&[byte]);
        }
        assert_eq!(hasher.finalize(), expected, "kind={kind:?}");
    }
}

#[test]
fn multi_chunk_irregular_streaming_equals_one_shot() {
    let mut buf = vec![0u8; 1024];
    let mut rng = Lcg::new(0x0123_4567_89AB_CDEF);
    rng.fill_bytes(&mut buf);

    let chunk_sizes = [0, 1, 3, 7, 13, 0, 29, 31, 64, 127];
    for kind in BOTH_KINDS {
        let expected = checksum(kind, &buf);
        let mut hasher = Crc32::new(kind);
        let mut offset = 0usize;
        let mut step = 0usize;
        while offset < buf.len() {
            let len = chunk_sizes[step % chunk_sizes.len()].min(buf.len() - offset);
            hasher.update(&buf[offset..offset + len]);
            offset += len;
            step += 1;
        }
        assert_eq!(hasher.finalize(), expected, "kind={kind:?}");
    }
}

#[test]
fn finalize_is_idempotent_and_non_consuming() {
    for kind in BOTH_KINDS {
        let mut hasher = Crc32::new(kind);
        assert_eq!(hasher.finalize(), 0);
        assert_eq!(hasher.finalize(), 0);

        hasher.update(b"1234");
        let mid = checksum(kind, b"1234");
        assert_eq!(hasher.finalize(), mid);
        assert_eq!(hasher.finalize(), mid);
        assert_eq!(hasher.finalize(), mid);

        hasher.update(b"56789");
        let full = checksum(kind, b"123456789");
        assert_eq!(hasher.finalize(), full);
        assert_eq!(hasher.finalize(), full);
    }
}

#[test]
fn reset_restores_fresh_state() {
    for kind in BOTH_KINDS {
        let mut hasher = Crc32::new(kind);
        hasher.update(b"some arbitrary payload to mutate state");
        assert_ne!(hasher.finalize(), 0);

        hasher.reset();
        assert_eq!(hasher.finalize(), 0);

        hasher.update(b"123456789");
        assert_eq!(hasher.finalize(), checksum(kind, b"123456789"));

        hasher.reset();
        hasher.update(b"a");
        assert_eq!(hasher.finalize(), checksum(kind, b"a"));
    }
}

#[test]
fn clone_diverges_independently() {
    for kind in BOTH_KINDS {
        let mut base = Crc32::new(kind);
        base.update(b"shared prefix ");

        let mut left = base.clone();
        let mut right = base.clone();

        left.update(b"alpha");
        right.update(b"omega");

        assert_eq!(left.finalize(), checksum(kind, b"shared prefix alpha"));
        assert_eq!(right.finalize(), checksum(kind, b"shared prefix omega"));
        assert_eq!(base.finalize(), checksum(kind, b"shared prefix "));
    }
}

#[test]
fn combine_seeded_random_pairs_ieee() {
    check_combine_random_pairs(Crc32Kind::Ieee, 0x243F_6A88_85A3_08D3);
}

#[test]
fn combine_seeded_random_pairs_castagnoli() {
    check_combine_random_pairs(Crc32Kind::Castagnoli, 0x1319_8A2E_0370_7344);
}

fn check_combine_random_pairs(kind: Crc32Kind, seed: u64) {
    let mut rng = Lcg::new(seed);
    let mut a = Vec::new();
    let mut b = Vec::new();
    let mut combined_buf = Vec::new();

    for case in 0..64 {
        let len_a = (rng.next_u64() as usize) % 257;
        let len_b = (rng.next_u64() as usize) % 257;
        a.resize(len_a, 0);
        b.resize(len_b, 0);
        rng.fill_bytes(&mut a);
        rng.fill_bytes(&mut b);

        combined_buf.clear();
        combined_buf.extend_from_slice(&a);
        combined_buf.extend_from_slice(&b);

        let crc_a = checksum(kind, &a);
        let crc_b = checksum(kind, &b);
        let expected = checksum(kind, &combined_buf);
        let got = combine(kind, crc_a, crc_b, b.len() as u64);

        assert_eq!(
            got, expected,
            "kind={kind:?} case={case} len_a={len_a} len_b={len_b}"
        );
    }
}

#[test]
fn combine_with_len_b_zero_returns_crc_a() {
    for kind in BOTH_KINDS {
        let crc_a = checksum(kind, b"123456789");
        assert_eq!(combine(kind, crc_a, 0, 0), crc_a);
        assert_eq!(combine(kind, 0, 0, 0), 0);
        // Must return crc_a even if caller passes a non-zero crc_b with len_b == 0.
        assert_eq!(combine(kind, crc_a, 0xDEAD_BEEF, 0), crc_a);
    }
}

#[test]
fn combine_associativity_and_empty_prefix() {
    let a = b"first segment";
    let b = b" + second segment + ";
    let c = b"third segment!";

    let mut abc = Vec::new();
    abc.extend_from_slice(a);
    abc.extend_from_slice(b);
    abc.extend_from_slice(c);

    for kind in BOTH_KINDS {
        let crc_a = checksum(kind, a);
        let crc_b = checksum(kind, b);
        let crc_c = checksum(kind, c);
        let expected = checksum(kind, &abc);

        let left_assoc = combine(
            kind,
            combine(kind, crc_a, crc_b, b.len() as u64),
            crc_c,
            c.len() as u64,
        );
        let right_assoc = combine(
            kind,
            crc_a,
            combine(kind, crc_b, crc_c, c.len() as u64),
            (b.len() + c.len()) as u64,
        );
        assert_eq!(left_assoc, expected);
        assert_eq!(right_assoc, expected);

        // Empty prefix A yields crc(B).
        assert_eq!(combine(kind, 0, crc_b, b.len() as u64), crc_b);
    }
}

#[test]
fn combine_large_zero_run_and_u64_max_no_panic() {
    let prefix = b"header";
    let zeros_len = 65_536usize;
    let zeros = vec![0u8; zeros_len];

    for kind in BOTH_KINDS {
        let mut full = Vec::with_capacity(prefix.len() + zeros_len);
        full.extend_from_slice(prefix);
        full.extend_from_slice(&zeros);

        let crc_prefix = checksum(kind, prefix);
        let crc_zeros = checksum(kind, &zeros);
        assert_eq!(
            combine(kind, crc_prefix, crc_zeros, zeros_len as u64),
            checksum(kind, &full)
        );

        // Smoke check extreme length value does not panic or overflow.
        let _ = combine(kind, crc_prefix, crc_zeros, u64::MAX);
    }
}

#[test]
fn single_bit_flip_sensitivity_256_positions() {
    let mut base = [0u8; 32];
    let mut rng = Lcg::new(0xF00D_FACE_B00C_CAFE);
    rng.fill_bytes(&mut base);

    for kind in BOTH_KINDS {
        let original = checksum(kind, &base);
        let mut flipped_values = BTreeSet::new();
        for bit_pos in 0..256usize {
            let mut mutated = base;
            mutated[bit_pos / 8] ^= 1u8 << (bit_pos % 8);
            let crc = checksum(kind, &mutated);
            assert_ne!(
                crc, original,
                "single-bit flip at bit {bit_pos} did not change CRC for {kind:?}"
            );
            flipped_values.insert(crc);
        }
        // Distinct single-bit flips over 256 positions produce distinct CRCs
        // (CRC-32 is linear, and the error syndromes are distinct mod poly).
        assert_eq!(flipped_values.len(), 256);
    }
}

#[test]
fn verify_true_and_false_both_kinds() {
    let samples: &[&[u8]] = &[b"", b"\x00", b"a", b"123456789", b"hello, reflect::crc32!"];
    for kind in BOTH_KINDS {
        for &sample in samples {
            let expected = checksum(kind, sample);
            assert!(verify(kind, sample, expected));
            assert!(!verify(kind, sample, expected ^ 1));
            assert!(!verify(kind, sample, !expected));
        }
    }
}

#[test]
fn one_mib_lcg_stable_golden_ieee_and_castagnoli() {
    let mut buf = vec![0u8; 1024 * 1024];
    let mut rng = Lcg::new(0x1234_5678_9ABC_DEF0);
    rng.fill_bytes(&mut buf);

    assert_eq!(checksum(Crc32Kind::Ieee, &buf), 0x2E8D_F82B);
    assert_eq!(checksum(Crc32Kind::Castagnoli, &buf), 0x7491_E198);
}

#[test]
fn types_implement_expected_traits() {
    fn assert_kind_traits<T: std::fmt::Debug + Clone + Copy + PartialEq + Eq + std::hash::Hash>() {}
    fn assert_hasher_traits<T: std::fmt::Debug + Clone>() {}

    assert_kind_traits::<Crc32Kind>();
    assert_hasher_traits::<Crc32>();

    let debug_str = format!("{:?}", Crc32::new(Crc32Kind::Ieee));
    assert!(debug_str.contains("Crc32"));
    assert_eq!(Crc32Kind::Ieee, Crc32Kind::Ieee);
    assert_ne!(Crc32Kind::Ieee, Crc32Kind::Castagnoli);
}
