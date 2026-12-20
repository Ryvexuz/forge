use std::collections::BTreeSet;
use std::error::Error;
use std::hash::{Hash, Hasher};

use reflect::fnv1a::{
    FNV32_OFFSET, FNV32_PRIME, FNV64_OFFSET, FNV64_PRIME, Fnv1a32, Fnv1a64, FnvError, fnv1a_32,
    fnv1a_64, fnv1a_64_lazy_mod, xor_fold_32_to_bits,
};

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

fn reference_fnv1a_32(bytes: &[u8]) -> u32 {
    let mut h = 0x811C_9DC5u32;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn reference_fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    h
}

#[test]
fn official_constants_match_spec() {
    assert_eq!(FNV32_OFFSET, 0x811C_9DC5);
    assert_eq!(FNV32_PRIME, 0x0100_0193);
    assert_eq!(FNV64_OFFSET, 0xCBF2_9CE4_8422_2325);
    assert_eq!(FNV64_PRIME, 0x0100_0000_01B3);
}

#[test]
fn official_vector_empty_32_and_64() {
    assert_eq!(fnv1a_32(b""), 0x811c_9dc5);
    assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(Fnv1a32::new().finish32(), FNV32_OFFSET);
    assert_eq!(Fnv1a64::new().finish64(), FNV64_OFFSET);
}

#[test]
fn official_vector_single_a_32_and_64() {
    assert_eq!(fnv1a_32(b"a"), 0xe40c_292c);
    assert_eq!(fnv1a_64(b"a"), 0xaf63_dc4c_8601_ec8c);
}

#[test]
fn official_vector_foobar_32_and_64() {
    assert_eq!(fnv1a_32(b"foobar"), 0xbf9c_f968);
    assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
}

#[test]
fn default_clone_eq_and_debug_traits() {
    let h32_new = Fnv1a32::new();
    let h32_default = Fnv1a32::default();
    assert_eq!(h32_new, h32_default);
    let mut h32_clone = h32_new.clone();
    h32_clone.update(b"x");
    assert_ne!(h32_new, h32_clone);
    assert!(format!("{h32_new:?}").contains("Fnv1a32"));

    let h64_new = Fnv1a64::new();
    let h64_default = Fnv1a64::default();
    assert_eq!(h64_new, h64_default);
    let mut h64_clone = h64_new.clone();
    h64_clone.update(b"x");
    assert_ne!(h64_new, h64_clone);
    assert!(format!("{h64_new:?}").contains("Fnv1a64"));
}

#[test]
fn streaming_split_every_offset_lcg64_32() {
    let mut buf = [0u8; 64];
    Lcg::new(0x1234_5678_9ABC_DEF0).fill_bytes(&mut buf);
    let expected = fnv1a_32(&buf);
    for split in 0..=buf.len() {
        let (left, right) = buf.split_at(split);
        let mut hasher = Fnv1a32::new();
        hasher.update(left);
        hasher.update(right);
        assert_eq!(hasher.finish32(), expected, "mismatch at split={split}");
    }
}

#[test]
fn streaming_split_every_offset_lcg64_64() {
    let mut buf = [0u8; 64];
    Lcg::new(0xDEAD_BEEF_CAFE_BABE).fill_bytes(&mut buf);
    let expected = fnv1a_64(&buf);
    for split in 0..=buf.len() {
        let (left, right) = buf.split_at(split);
        let mut hasher = Fnv1a64::new();
        hasher.update(left);
        hasher.update(right);
        assert_eq!(hasher.finish64(), expected, "mismatch at split={split}");
    }
}

#[test]
fn streaming_byte_by_byte_equals_oneshot() {
    let mut buf = [0u8; 256];
    Lcg::new(42).fill_bytes(&mut buf);

    let mut h32 = Fnv1a32::new();
    let mut h64 = Fnv1a64::new();
    for byte in &buf {
        h32.update(std::slice::from_ref(byte));
        h64.update(std::slice::from_ref(byte));
    }

    assert_eq!(h32.finish32(), fnv1a_32(&buf));
    assert_eq!(h64.finish64(), fnv1a_64(&buf));
}

#[test]
fn streaming_multi_chunk_and_empty_updates() {
    let mut buf = [0u8; 100];
    Lcg::new(777).fill_bytes(&mut buf);
    let chunks = [0usize, 1, 3, 0, 7, 13, 0, 29, 47];
    let mut cursor = 0;

    let mut h32 = Fnv1a32::new();
    let mut h64 = Fnv1a64::new();
    for size in chunks {
        let slice = &buf[cursor..cursor + size];
        h32.update(slice);
        h64.update(slice);
        cursor += size;
    }
    assert_eq!(cursor, buf.len());
    assert_eq!(h32.finish32(), fnv1a_32(&buf));
    assert_eq!(h64.finish64(), fnv1a_64(&buf));
}

#[test]
fn finish_is_non_destructive() {
    let mut h32 = Fnv1a32::new();
    h32.update(b"foo");
    let mid32_a = h32.finish32();
    let mid32_b = h32.finish32();
    assert_eq!(mid32_a, mid32_b);
    assert_eq!(mid32_a, fnv1a_32(b"foo"));
    h32.update(b"bar");
    assert_eq!(h32.finish32(), fnv1a_32(b"foobar"));

    let mut h64 = Fnv1a64::new();
    h64.update(b"foo");
    let mid64_a = h64.finish64();
    let mid64_b = h64.finish64();
    assert_eq!(mid64_a, mid64_b);
    assert_eq!(mid64_a, fnv1a_64(b"foo"));
    h64.update(b"bar");
    assert_eq!(h64.finish64(), fnv1a_64(b"foobar"));
}

#[test]
fn hasher_trait_parity_with_oneshot_and_streaming() {
    let inputs: &[&[u8]] = &[b"", b"a", b"foobar", b"\x00\x01\xfe\xff"];
    for &data in inputs {
        let mut via_trait = Fnv1a64::new();
        via_trait.write(data);
        assert_eq!(via_trait.finish(), fnv1a_64(data));
        assert_eq!(via_trait.finish(), via_trait.finish64());
    }

    let mut split_trait = Fnv1a64::new();
    split_trait.write(b"foo");
    split_trait.write(b"");
    split_trait.write(b"bar");
    assert_eq!(split_trait.finish(), 0x8594_4171_f739_67e8);
}

#[test]
fn hasher_trait_supports_std_hash_types() {
    let mut h1 = Fnv1a64::new();
    ("broadsword", 42u64, true).hash(&mut h1);
    let mut h2 = Fnv1a64::new();
    ("broadsword", 42u64, true).hash(&mut h2);
    let mut h3 = Fnv1a64::new();
    ("broadsword", 43u64, true).hash(&mut h3);

    assert_eq!(h1.finish(), h2.finish());
    assert_ne!(h1.finish(), h3.finish());
}

#[test]
fn distinct_hashes_for_ab_vs_ba() {
    assert_ne!(fnv1a_32(b"ab"), fnv1a_32(b"ba"));
    assert_ne!(fnv1a_64(b"ab"), fnv1a_64(b"ba"));
}

#[test]
fn distinct_hashes_for_all_256_single_bytes() {
    let mut set32 = BTreeSet::new();
    let mut set64 = BTreeSet::new();
    for b in 0u8..=u8::MAX {
        set32.insert(fnv1a_32(&[b]));
        set64.insert(fnv1a_64(&[b]));
    }
    assert_eq!(set32.len(), 256);
    assert_eq!(set64.len(), 256);
}

#[test]
fn high_bit_bytes_and_wrapping_no_panic() {
    let all_ff = vec![0xFFu8; 4096];
    let alt: Vec<u8> = (0..4096)
        .map(|i| if i % 2 == 0 { 0x00 } else { 0xFF })
        .collect();

    assert_eq!(fnv1a_32(&all_ff), reference_fnv1a_32(&all_ff));
    assert_eq!(fnv1a_64(&all_ff), reference_fnv1a_64(&all_ff));
    assert_eq!(fnv1a_32(&alt), reference_fnv1a_32(&alt));
    assert_eq!(fnv1a_64(&alt), reference_fnv1a_64(&alt));
    assert_ne!(fnv1a_32(&all_ff), fnv1a_32(&alt));
    assert_ne!(fnv1a_64(&all_ff), fnv1a_64(&alt));
}

#[test]
fn matches_naive_byte_oriented_reference() {
    let mut lcg = Lcg::new(0x0102_0304_0506_0708);
    for len in [0usize, 1, 2, 3, 7, 8, 15, 16, 31, 32, 63, 128] {
        let mut buf = vec![0u8; len];
        lcg.fill_bytes(&mut buf);
        assert_eq!(fnv1a_32(&buf), reference_fnv1a_32(&buf));
        assert_eq!(fnv1a_64(&buf), reference_fnv1a_64(&buf));
    }
}

#[test]
fn one_mib_input_completes_and_is_stable() {
    let mut buf = vec![0u8; 1024 * 1024];
    Lcg::new(0x9E37_79B9_7F4A_7C15).fill_bytes(&mut buf);

    let first32 = fnv1a_32(&buf);
    let second32 = fnv1a_32(&buf);
    let first64 = fnv1a_64(&buf);
    let second64 = fnv1a_64(&buf);

    assert_eq!(first32, second32);
    assert_eq!(first64, second64);

    let mut s32 = Fnv1a32::new();
    let mut s64 = Fnv1a64::new();
    for chunk in buf.chunks(4093) {
        s32.update(chunk);
        s64.update(chunk);
    }
    assert_eq!(s32.finish32(), first32);
    assert_eq!(s64.finish64(), first64);
}

#[test]
fn lazy_mod_zero_returns_error() {
    assert_eq!(fnv1a_64_lazy_mod(b"", 0), Err(FnvError::ZeroModulus));
    assert_eq!(fnv1a_64_lazy_mod(b"foobar", 0), Err(FnvError::ZeroModulus));
}

#[test]
fn lazy_mod_range_and_exact_remainder() {
    let moduli = [1u64, 2, 3, 7, 16, 97, 1024, 1_000_000_007, u64::MAX];
    let inputs: &[&[u8]] = &[b"", b"a", b"foobar", b"broadsword-fnv1a"];

    for &data in inputs {
        let full = fnv1a_64(data);
        for &m in &moduli {
            let result = fnv1a_64_lazy_mod(data, m).expect("non-zero modulus");
            assert!(result < m, "result {result} not < modulus {m}");
            assert_eq!(result, full % m);
        }
        assert_eq!(fnv1a_64_lazy_mod(data, 1), Ok(0));
    }
}

#[test]
fn xor_fold_invalid_bits_return_error() {
    for bits in [0u32, 32, 33, 64, u32::MAX] {
        assert_eq!(
            xor_fold_32_to_bits(0xDEAD_BEEF, bits),
            Err(FnvError::BadFoldBits),
            "expected BadFoldBits for bits={bits}"
        );
    }
}

#[test]
fn xor_fold_all_valid_bits_in_range() {
    let mut lcg = Lcg::new(0x55AA_55AA_F00D_FACE);
    let mut values = vec![0u32, 1, 0x7FFF_FFFF, 0x8000_0000, u32::MAX];
    for _ in 0..32 {
        values.push(lcg.next_u64() as u32);
    }

    for bits in 1..=31 {
        let limit = 1u32 << bits;
        for &h in &values {
            let folded = xor_fold_32_to_bits(h, bits).expect("valid bits in 1..=31");
            assert!(
                folded < limit,
                "folded {folded:#x} not < 2^{bits} ({limit:#x}) for h={h:#x}"
            );
        }
    }
}

#[test]
fn xor_fold_matches_classic_formula_for_16_to_31() {
    let mut lcg = Lcg::new(0x1357_9BDF_2468_ACE0);
    for _ in 0..64 {
        let h = lcg.next_u64() as u32;
        for bits in 16..=31 {
            let mask = (1u32 << bits) - 1;
            let expected = ((h >> bits) ^ h) & mask;
            assert_eq!(xor_fold_32_to_bits(h, bits), Ok(expected));
        }
    }
}

#[test]
fn xor_fold_low_bits_incorporate_all_input_bits() {
    // Flipping the MSB must change the folded output for every bit width in 1..=31.
    for bits in 1..=31 {
        let base = xor_fold_32_to_bits(0x0000_0000, bits).expect("valid bits");
        let flipped_msb = xor_fold_32_to_bits(0x8000_0000, bits).expect("valid bits");
        assert_eq!(base, 0);
        assert_ne!(
            flipped_msb, base,
            "MSB did not affect fold output for bits={bits}"
        );
    }
}

#[test]
fn xor_fold_is_const_usable() {
    const FOLDED_24: Result<u32, FnvError> = xor_fold_32_to_bits(0xbf9c_f968, 24);
    assert_eq!(
        FOLDED_24,
        Ok(((0xbf9c_f968u32 >> 24) ^ 0xbf9c_f968) & 0x00FF_FFFF)
    );
}

#[test]
fn determinism_across_repeated_runs() {
    let sample = b"deterministic-fnv1a-payload";
    let expected32 = fnv1a_32(sample);
    let expected64 = fnv1a_64(sample);
    let expected_mod = fnv1a_64_lazy_mod(sample, 997);
    let expected_fold = xor_fold_32_to_bits(expected32, 19);

    for _ in 0..10 {
        assert_eq!(fnv1a_32(sample), expected32);
        assert_eq!(fnv1a_64(sample), expected64);
        assert_eq!(fnv1a_64_lazy_mod(sample, 997), expected_mod);
        assert_eq!(xor_fold_32_to_bits(expected32, 19), expected_fold);
    }
}

#[test]
fn fnv_error_display_and_std_error() {
    let z = FnvError::ZeroModulus;
    let b = FnvError::BadFoldBits;
    assert_ne!(z, b);
    assert_eq!(z, z);
    let z_copy = z;
    assert_eq!(z, z_copy);

    let z_msg = z.to_string();
    let b_msg = b.to_string();
    assert!(!z_msg.is_empty());
    assert!(!b_msg.is_empty());
    assert_ne!(z_msg, b_msg);

    let err_ref: &dyn Error = &z;
    assert!(err_ref.source().is_none());
}
