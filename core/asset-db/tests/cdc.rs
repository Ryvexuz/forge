use std::collections::BTreeSet;

use asset_db::cdc::{
    CdcError, CdcParams, Chunk, Chunker, DEFAULT_AVG_SIZE, DEFAULT_MAX_SIZE, DEFAULT_MIN_SIZE,
    GEAR, MAX_CHUNK_SIZE, MIN_CHUNK_SIZE, chunk_slice,
};
use asset_db::fnv1a_64;

/// Deterministic 64-bit LCG (Knuth MMIX constants) generating pseudo-random bytes.
fn lcg_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        out.push((state >> 56) as u8);
    }
    out
}

/// Runs the streaming `Chunker` over `data` using the given slice lengths (cycling if needed).
fn stream_with_splits(data: &[u8], params: CdcParams, split_sizes: &[usize]) -> Vec<Chunk> {
    let mut chunker = Chunker::new(params);
    let mut out = Vec::new();
    let mut pos = 0;
    let mut idx = 0;
    while pos < data.len() {
        let step = split_sizes[idx % split_sizes.len()];
        idx += 1;
        let end = (pos + step).min(data.len());
        out.extend(chunker.push(&data[pos..end]));
        pos = end;
    }
    if let Some(last) = chunker.finish() {
        out.push(last);
    }
    out
}

/// Verifies all fundamental CDC tiling, length-bound, and fingerprint invariants.
fn assert_tiling_invariants(data: &[u8], chunks: &[Chunk], params: CdcParams) {
    if data.is_empty() {
        assert!(chunks.is_empty(), "empty input must yield zero chunks");
        return;
    }
    assert!(!chunks.is_empty(), "non-empty input must yield >= 1 chunk");
    assert_eq!(chunks[0].offset, 0, "first chunk must start at offset 0");

    let mut expected_offset = 0_u64;
    let mut total_len = 0_u64;

    for (i, chunk) in chunks.iter().enumerate() {
        assert_eq!(
            chunk.offset, expected_offset,
            "chunk {i} offset must be contiguous"
        );
        assert!(chunk.len > 0, "chunk {i} must be non-empty");
        assert!(
            chunk.len <= params.max(),
            "chunk {i} len {} exceeds max {}",
            chunk.len,
            params.max()
        );
        if i + 1 < chunks.len() {
            assert!(
                chunk.len >= params.min(),
                "non-final chunk {i} len {} below min {}",
                chunk.len,
                params.min()
            );
        }

        let start = chunk.offset as usize;
        let end = start + chunk.len as usize;
        assert_eq!(
            chunk.fingerprint,
            fnv1a_64(&data[start..end]),
            "chunk {i} fingerprint must match FNV-1a 64 of its bytes"
        );

        expected_offset += u64::from(chunk.len);
        total_len += u64::from(chunk.len);
    }

    assert_eq!(
        total_len,
        data.len() as u64,
        "sum of chunk lengths must equal input length"
    );
}

#[test]
fn params_default_values_and_masks() {
    let p = CdcParams::default();
    assert_eq!(p.min(), 2 * 1024);
    assert_eq!(p.avg(), 8 * 1024);
    assert_eq!(p.max(), 64 * 1024);
    assert_eq!(p.min(), DEFAULT_MIN_SIZE);
    assert_eq!(p.avg(), DEFAULT_AVG_SIZE);
    assert_eq!(p.max(), DEFAULT_MAX_SIZE);

    // log2(8192) = 13 -> mask_s has 15 bits, mask_l has 11 bits, mask_l is a subset of mask_s.
    assert_eq!(p.mask_s().count_ones(), 15);
    assert_eq!(p.mask_l().count_ones(), 11);
    assert_eq!(p.mask_s() & p.mask_l(), p.mask_l());
}

#[test]
fn params_reject_min_below_64() {
    assert_eq!(CdcParams::new(0, 128, 256), Err(CdcError::InvalidParams));
    assert_eq!(CdcParams::new(1, 128, 256), Err(CdcError::InvalidParams));
    assert_eq!(CdcParams::new(63, 128, 256), Err(CdcError::InvalidParams));
}

#[test]
fn params_accept_valid_boundary_extrema() {
    let smallest = CdcParams::new(MIN_CHUNK_SIZE, 128, 129).expect("valid tightest lower bound");
    assert_eq!(smallest.min(), 64);
    assert_eq!(smallest.avg(), 128);
    assert_eq!(smallest.max(), 129);
    assert_eq!(smallest.mask_s().count_ones(), 9);
    assert_eq!(smallest.mask_l().count_ones(), 5);

    let largest = CdcParams::new(MIN_CHUNK_SIZE, 32 * 1024 * 1024, MAX_CHUNK_SIZE)
        .expect("valid upper bound");
    assert_eq!(largest.max(), 64 * 1024 * 1024);
    assert_eq!(largest.mask_s().count_ones(), 27);
    assert_eq!(largest.mask_l().count_ones(), 23);
}

#[test]
fn params_reject_min_ge_avg() {
    assert_eq!(CdcParams::new(128, 128, 256), Err(CdcError::InvalidParams));
    assert_eq!(CdcParams::new(256, 128, 512), Err(CdcError::InvalidParams));
    assert_eq!(
        CdcParams::new(8192, 8192, 65536),
        Err(CdcError::InvalidParams)
    );
}

#[test]
fn params_reject_avg_ge_max() {
    assert_eq!(CdcParams::new(64, 256, 256), Err(CdcError::InvalidParams));
    assert_eq!(CdcParams::new(64, 512, 256), Err(CdcError::InvalidParams));
    assert_eq!(
        CdcParams::new(2048, 65536, 65536),
        Err(CdcError::InvalidParams)
    );
}

#[test]
fn params_reject_max_above_64_mib() {
    assert_eq!(
        CdcParams::new(64, 128, MAX_CHUNK_SIZE + 1),
        Err(CdcError::InvalidParams)
    );
    assert_eq!(
        CdcParams::new(2048, 8192, u32::MAX),
        Err(CdcError::InvalidParams)
    );
}

#[test]
fn params_reject_non_power_of_two_avg() {
    for bad_avg in [0_u32, 96, 100, 192, 300, 1000, 6000, 12_288, 65_535] {
        assert_eq!(
            CdcParams::new(64, bad_avg, 131_072),
            Err(CdcError::InvalidParams),
            "non-power-of-two avg {bad_avg} must be rejected"
        );
    }
}

#[test]
fn cdc_error_display_and_error_trait() {
    let err = CdcError::InvalidParams;
    let msg = err.to_string();
    assert!(!msg.is_empty());
    let dyn_err: &dyn std::error::Error = &err;
    assert!(dyn_err.source().is_none());
}

#[test]
fn empty_input_yields_zero_chunks() {
    let p = CdcParams::default();
    assert!(chunk_slice(&[], p).is_empty());

    let chunker = Chunker::new(p);
    assert!(chunker.finish().is_none());

    let mut chunker = Chunker::new(p);
    assert!(chunker.push(&[]).is_empty());
    assert!(chunker.push(&[]).is_empty());
    assert!(chunker.finish().is_none());
}

#[test]
fn input_smaller_than_min_becomes_one_chunk() {
    let p = CdcParams::default();
    for len in [1_usize, 7, 63, 64, 512, (p.min() - 1) as usize] {
        let data = lcg_bytes(len, 0x1234 + len as u64);
        let chunks = chunk_slice(&data, p);
        assert_eq!(chunks.len(), 1, "input of len {len} < min must be 1 chunk");
        assert_eq!(chunks[0].offset, 0);
        assert_eq!(chunks[0].len, len as u32);
        assert_eq!(chunks[0].fingerprint, fnv1a_64(&data));

        let streamed = stream_with_splits(&data, p, &[1]);
        assert_eq!(streamed, chunks);
    }
}

#[test]
fn all_zero_input_gives_max_sized_chunks() {
    let p = CdcParams::default();
    let max = p.max() as usize;

    // Exact multiple of max.
    let zeros_exact = vec![0_u8; max * 3];
    let chunks_exact = chunk_slice(&zeros_exact, p);
    assert_eq!(chunks_exact.len(), 3);
    for (i, c) in chunks_exact.iter().enumerate() {
        assert_eq!(c.offset, (i * max) as u64);
        assert_eq!(c.len, p.max());
    }
    assert_tiling_invariants(&zeros_exact, &chunks_exact, p);
    assert_eq!(stream_with_splits(&zeros_exact, p, &[4096]), chunks_exact);

    // Non-multiple of max with trailing remainder.
    let tail = 1234_usize;
    let zeros_rem = vec![0_u8; max * 2 + tail];
    let chunks_rem = chunk_slice(&zeros_rem, p);
    assert_eq!(chunks_rem.len(), 3);
    assert_eq!(chunks_rem[0].len, p.max());
    assert_eq!(chunks_rem[1].len, p.max());
    assert_eq!(chunks_rem[2].len, tail as u32);
    assert_tiling_invariants(&zeros_rem, &chunks_rem, p);

    // Also verify with minimum possible avg (128 -> smallest mask_l of 5 bits).
    let small_p = CdcParams::new(64, 128, 512).unwrap();
    let small_zeros = vec![0_u8; 512 * 4 + 17];
    let small_chunks = chunk_slice(&small_zeros, small_p);
    assert_eq!(small_chunks.len(), 5);
    for c in &small_chunks[..4] {
        assert_eq!(c.len, 512);
    }
    assert_eq!(small_chunks[4].len, 17);
}

#[test]
fn max_boundary_forced_cut() {
    // All-zero bytes never hit a content cut, exercising forced cuts at exact max
    // and verifying both chunk_slice and streaming Chunker handle exact max cuts
    // without leaving a zero-length trailing chunk.
    let p = CdcParams::new(64, 128, 200).unwrap();
    let data = vec![0_u8; 600];
    let chunks = chunk_slice(&data, p);
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].offset, 0);
    assert_eq!(chunks[0].len, 200);
    assert_eq!(chunks[1].offset, 200);
    assert_eq!(chunks[1].len, 200);
    assert_eq!(chunks[2].offset, 400);
    assert_eq!(chunks[2].len, 200);

    let mut chunker = Chunker::new(p);
    let emitted = chunker.push(&data);
    assert_eq!(emitted, chunks);
    assert!(
        chunker.finish().is_none(),
        "finish after exact forced cut must return None"
    );
}

#[test]
fn tiling_invariant_on_1_mib_lcg_data() {
    let data = lcg_bytes(1024 * 1024, 0x0bad_c0de_1234_5678);
    let p = CdcParams::default();
    let chunks = chunk_slice(&data, p);
    assert!(
        chunks.len() > 50,
        "1 MiB with 8 KiB avg should produce many chunks"
    );
    assert_tiling_invariants(&data, &chunks, p);
}

#[test]
fn mean_chunk_size_within_25_percent_of_avg() {
    let data = lcg_bytes(1024 * 1024, 0xfeed_face_cafe_babe);

    for p in [
        CdcParams::default(),
        CdcParams::new(512, 2048, 16_384).unwrap(),
        CdcParams::new(1024, 4096, 32_768).unwrap(),
    ] {
        let chunks = chunk_slice(&data, p);
        assert_tiling_invariants(&data, &chunks, p);
        let mean = data.len() as f64 / chunks.len() as f64;
        let avg = f64::from(p.avg());
        let lo = avg * 0.75;
        let hi = avg * 1.25;
        assert!(
            (lo..=hi).contains(&mean),
            "mean chunk size {mean:.1} outside +/-25% of avg {avg} ([{lo:.1}, {hi:.1}])"
        );
    }
}

#[test]
fn streaming_equals_slice_1_byte_splits() {
    let data = lcg_bytes(64 * 1024, 0x1111_2222_3333_4444);
    let p = CdcParams::new(256, 1024, 4096).unwrap();
    let expected = chunk_slice(&data, p);
    let streamed = stream_with_splits(&data, p, &[1]);
    assert_eq!(streamed, expected);
    assert_tiling_invariants(&data, &streamed, p);
}

#[test]
fn streaming_equals_slice_7_byte_splits() {
    let data = lcg_bytes(256 * 1024, 0x7777_6666_5555_4444);
    let p = CdcParams::default();
    let expected = chunk_slice(&data, p);
    let streamed = stream_with_splits(&data, p, &[7]);
    assert_eq!(streamed, expected);
}

#[test]
fn streaming_equals_slice_random_splits() {
    let data = lcg_bytes(256 * 1024, 0x9999_8888_7777_6666);
    let p = CdcParams::default();
    let expected = chunk_slice(&data, p);

    // Deterministic pseudo-random split sizes including 0-byte empty pushes.
    let mut state = 0xdead_beef_cafe_1234_u64;
    let mut chunker = Chunker::new(p);
    let mut streamed = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let step = ((state >> 48) as usize) % 512;
        let end = (pos + step).min(data.len());
        streamed.extend(chunker.push(&data[pos..end]));
        pos = end;
    }
    if let Some(last) = chunker.finish() {
        streamed.push(last);
    }
    assert_eq!(streamed, expected);
}

#[test]
fn streaming_equals_slice_single_shot_and_exact_boundary() {
    let data = lcg_bytes(256 * 1024, 0xabcd_ef01_2345_6789);
    let p = CdcParams::default();
    let expected = chunk_slice(&data, p);

    // Single-shot push of the entire buffer.
    let mut chunker = Chunker::new(p);
    let mut streamed = chunker.push(&data);
    if let Some(last) = chunker.finish() {
        streamed.push(last);
    }
    assert_eq!(streamed, expected);

    // Truncate to an exact internal boundary: push emits all chunks, finish returns None.
    assert!(expected.len() >= 3);
    let boundary = (expected[1].offset + u64::from(expected[1].len)) as usize;
    let prefix = &data[..boundary];
    let mut exact_chunker = Chunker::new(p);
    let emitted = exact_chunker.push(prefix);
    assert_eq!(emitted, &expected[..2]);
    assert!(
        exact_chunker.finish().is_none(),
        "input ending on an exact content cut must yield finish() == None"
    );
    assert_eq!(chunk_slice(prefix, p), emitted);
}

#[test]
fn insertion_locality_1_byte_at_500_kib() {
    let original = lcg_bytes(1024 * 1024, 0x3141_5926_5358_9793);
    let insert_pos = 500 * 1024;
    let mut modified = Vec::with_capacity(original.len() + 1);
    modified.extend_from_slice(&original[..insert_pos]);
    modified.push(0xA5);
    modified.extend_from_slice(&original[insert_pos..]);

    let p = CdcParams::default();
    let orig_chunks = chunk_slice(&original, p);
    let mod_chunks = chunk_slice(&modified, p);
    assert_tiling_invariants(&original, &orig_chunks, p);
    assert_tiling_invariants(&modified, &mod_chunks, p);

    // Map each internal boundary to its coordinate in `original` (shifting back by 1 after insert_pos).
    let orig_bounds: BTreeSet<u64> = orig_chunks
        .iter()
        .take(orig_chunks.len() - 1)
        .map(|c| c.offset + u64::from(c.len))
        .collect();
    let mod_bounds: BTreeSet<u64> = mod_chunks
        .iter()
        .take(mod_chunks.len() - 1)
        .map(|c| {
            let b = c.offset + u64::from(c.len);
            if b > insert_pos as u64 { b - 1 } else { b }
        })
        .collect();

    let changed_boundaries = orig_bounds.symmetric_difference(&mod_bounds).count();
    assert!(
        changed_boundaries <= 2,
        "inserting 1 byte at 500 KiB changed {changed_boundaries} boundaries (expected <= 2)"
    );

    // All chunks strictly before the insertion point must be completely unchanged.
    for (a, b) in orig_chunks.iter().zip(mod_chunks.iter()) {
        if a.offset + u64::from(a.len) <= insert_pos as u64 {
            assert_eq!(a, b);
        } else {
            break;
        }
    }

    // Tail chunks after re-sync must have identical lengths and fingerprints (offset shifted +1).
    let mut matched_tail = 0_usize;
    for (a, b) in orig_chunks.iter().rev().zip(mod_chunks.iter().rev()) {
        if a.offset > insert_pos as u64 && a.offset + 1 == b.offset {
            assert_eq!(a.len, b.len);
            assert_eq!(a.fingerprint, b.fingerprint);
            matched_tail += 1;
        } else {
            break;
        }
    }
    assert!(
        matched_tail > 20,
        "expected chunks after 500 KiB to re-sync; only {matched_tail} tail chunks matched"
    );
}

#[test]
fn deletion_locality_1_byte_at_500_kib() {
    let original = lcg_bytes(1024 * 1024, 0x2718_2818_2845_9045);
    let delete_pos = 500 * 1024;
    let mut modified = Vec::with_capacity(original.len() - 1);
    modified.extend_from_slice(&original[..delete_pos]);
    modified.extend_from_slice(&original[delete_pos + 1..]);

    let p = CdcParams::default();
    let orig_chunks = chunk_slice(&original, p);
    let mod_chunks = chunk_slice(&modified, p);
    assert_tiling_invariants(&original, &orig_chunks, p);
    assert_tiling_invariants(&modified, &mod_chunks, p);

    let orig_bounds: BTreeSet<u64> = orig_chunks
        .iter()
        .take(orig_chunks.len() - 1)
        .map(|c| c.offset + u64::from(c.len))
        .collect();
    let mod_bounds: BTreeSet<u64> = mod_chunks
        .iter()
        .take(mod_chunks.len() - 1)
        .map(|c| {
            let b = c.offset + u64::from(c.len);
            if b >= delete_pos as u64 { b + 1 } else { b }
        })
        .collect();

    let changed_boundaries = orig_bounds.symmetric_difference(&mod_bounds).count();
    assert!(
        changed_boundaries <= 2,
        "deleting 1 byte at 500 KiB changed {changed_boundaries} boundaries (expected <= 2)"
    );

    // Chunks after re-sync must have identical lengths and fingerprints (offset shifted -1).
    let mut matched_tail = 0_usize;
    for (a, b) in orig_chunks.iter().rev().zip(mod_chunks.iter().rev()) {
        if a.offset > delete_pos as u64 && a.offset - 1 == b.offset {
            assert_eq!(a.len, b.len);
            assert_eq!(a.fingerprint, b.fingerprint);
            matched_tail += 1;
        } else {
            break;
        }
    }
    assert!(
        matched_tail > 20,
        "expected chunks after 500 KiB to re-sync; only {matched_tail} tail chunks matched"
    );
}

#[test]
fn gear_table_golden_first_and_last_entries() {
    assert_eq!(GEAR.len(), 256);
    assert_eq!(GEAR[0], 0x2cb0_f69f_4abe_a221);
    assert_eq!(GEAR[255], 0xe23f_a3d2_ba84_472e);

    // All 256 entries must be non-zero and pairwise distinct.
    let unique: BTreeSet<u64> = GEAR.iter().copied().collect();
    assert_eq!(unique.len(), 256);
    assert!(!unique.contains(&0));
}

#[test]
fn fingerprint_golden_values() {
    let p = CdcParams::default();

    let c_a = chunk_slice(b"a", p);
    assert_eq!(c_a.len(), 1);
    assert_eq!(c_a[0].fingerprint, 0xaf63_dc4c_8601_ec8c);

    let c_foobar = chunk_slice(b"foobar", p);
    assert_eq!(c_foobar.len(), 1);
    assert_eq!(c_foobar[0].fingerprint, 0x8594_4171_f739_67e8);

    // Streaming produces the exact same golden fingerprint.
    let mut chunker = Chunker::new(p);
    assert!(chunker.push(b"foo").is_empty());
    assert!(chunker.push(b"bar").is_empty());
    let streamed = chunker.finish().expect("final chunk");
    assert_eq!(streamed.fingerprint, 0x8594_4171_f739_67e8);
    assert_eq!(streamed.offset, 0);
    assert_eq!(streamed.len, 6);
}

#[test]
fn determinism_fixed_golden_boundaries() {
    let data = lcg_bytes(16 * 1024, 0x0123_4567_89ab_cdef);
    let p = CdcParams::new(256, 1024, 4096).unwrap();
    let chunks = chunk_slice(&data, p);
    assert_tiling_invariants(&data, &chunks, p);

    const GOLDEN: &[(u64, u32, u64)] = &[
        (0, 1196, 0xbed9_134f_dadf_60c2),
        (1196, 1356, 0x17c1_c402_b0c7_84d6),
        (2552, 774, 0xc405_b9df_630e_508a),
        (3326, 2004, 0x40af_7a14_aed5_e3bf),
        (5330, 1547, 0xc801_ffc2_66b1_a011),
        (6877, 1141, 0x923a_756b_fe62_1162),
        (8018, 1040, 0x5c15_1a52_4ecf_622e),
        (9058, 1242, 0x1bc9_9fd8_9753_a216),
        (10300, 1323, 0x4070_e8e6_49f9_0584),
        (11623, 1282, 0xc2e6_7154_b02c_5066),
        (12905, 1277, 0xcb92_13e4_8afa_c83b),
        (14182, 1156, 0xaa96_b91e_36e4_90b5),
        (15338, 1046, 0xf784_9c64_d1b2_d909),
    ];

    let actual: Vec<(u64, u32, u64)> = chunks
        .iter()
        .map(|c| (c.offset, c.len, c.fingerprint))
        .collect();
    assert_eq!(actual, GOLDEN);

    // Verify repeated slice and streaming runs match the exact golden snapshot.
    assert_eq!(chunk_slice(&data, p), chunks);
    assert_eq!(stream_with_splits(&data, p, &[13, 0, 29, 1]), chunks);
}

#[test]
fn tight_params_edge_cases_streaming_matches_slice() {
    for p in [
        CdcParams::new(64, 128, 129).unwrap(),
        CdcParams::new(127, 128, 129).unwrap(),
        CdcParams::new(64, 128, 256).unwrap(),
    ] {
        for len in [1_usize, 63, 64, 65, 127, 128, 129, 130, 513] {
            let data = lcg_bytes(len, 0x55aa_0000 + len as u64);
            let slice_chunks = chunk_slice(&data, p);
            assert_tiling_invariants(&data, &slice_chunks, p);
            assert_eq!(stream_with_splits(&data, p, &[1]), slice_chunks);
            assert_eq!(stream_with_splits(&data, p, &[7]), slice_chunks);
        }
    }
}
