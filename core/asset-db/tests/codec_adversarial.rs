use std::collections::BTreeMap;
use std::sync::Arc;

use asset_db::{
    AssetDb, AssetDbError, BSDC_RKYV_LZ4_HEADER_LEN, DerivedCache, DerivedKey, PackedCsrGraph,
    PackedCsrGraphSnapshot, ProvenanceRecord, decode_rkyv_lz4_with_limit,
    decompress_lz4_size_prepended_guarded, encode_rkyv_lz4, sha256_hex,
};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "asset_db_acq_adv_{name}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn packed_csr_and_derived_cache_rkyv_lz4_roundtrip() {
    let mut db = AssetDb::new();
    let mut ids = Vec::new();
    for i in 0..200 {
        let id = db.upsert(
            format!("asset://{i:04}.mesh"),
            asset_db::AssetKind::Mesh,
            vec![i as u8; 32],
            BTreeMap::new(),
        );
        ids.push(id);
    }
    for i in 1..200 {
        db.add_dependency(ids[i], ids[i / 2]).unwrap();
    }
    let snap_graph: Arc<PackedCsrGraph> = db.snapshot_packed_graph();
    let encoded = snap_graph.to_rkyv_lz4_bytes().unwrap();

    // Zero-copy validated view without full deserialization
    let archive = PackedCsrGraph::access_rkyv_lz4(&encoded, 16 * 1024 * 1024).unwrap();
    let archived = archive.archived().unwrap();
    assert_eq!(archived.n.to_native(), 200);
    assert_eq!(archived.edge_count.to_native(), 199);

    // Full graph reconstruction & parity
    let loaded = PackedCsrGraph::from_rkyv_lz4_bytes(&encoded, 16 * 1024 * 1024).unwrap();
    assert_eq!(loaded.node_count(), snap_graph.node_count());
    assert_eq!(loaded.edge_count(), snap_graph.edge_count());
    for &id in &ids {
        assert_eq!(loaded.dependencies(id), snap_graph.dependencies(id));
        assert_eq!(loaded.dependents(id), snap_graph.dependents(id));
    }

    // DerivedCache typed rkyv+lz4 round-trip & index snapshot round-trip
    let dir = temp_dir("cache_rt");
    let mut cache = DerivedCache::open(&dir).unwrap();
    let key = DerivedKey::from_params(sha256_hex(b"src"), "csr_bake", b"p=1").unwrap();
    let prov = ProvenanceRecord::new("broadsword-test", "1.0", "csr_bake", vec![], BTreeMap::new());
    cache
        .put_rkyv_lz4(key.clone(), &snap_graph.to_snapshot(), prov)
        .unwrap();

    let got_arch = cache
        .get_rkyv_lz4::<PackedCsrGraphSnapshot>(&key, 16 * 1024 * 1024)
        .unwrap()
        .expect("cache hit");
    assert_eq!(got_arch.archived().unwrap().n.to_native(), 200);

    let idx_path = dir.join("index.bsdc.lz4");
    cache.save_index_rkyv_lz4(&idx_path).unwrap();
    let loaded_entries = DerivedCache::load_index_rkyv_lz4(&idx_path, 16 * 1024 * 1024).unwrap();
    assert_eq!(loaded_entries.len(), 1);
    assert_eq!(loaded_entries[0].key, key);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn adversarial_corrupted_magic_truncated_tampered_offsets_and_bomb_guard() {
    let graph = PackedCsrGraph::from_dense_dag_edges(64, &(1..64).map(|i| (i, i - 1)).collect::<Vec<_>>());
    let valid = graph.to_rkyv_lz4_bytes().unwrap();

    // 1. corrupted_magic: flip each magic byte and verify clean error, 0 panics
    for pos in 0..8 {
        let mut bad = valid.clone();
        bad[pos] ^= 0xFF;
        let err = PackedCsrGraph::access_rkyv_lz4(&bad, 1024 * 1024)
            .err()
            .expect("corrupted magic must fail");
        assert!(matches!(err, AssetDbError::CorruptStore(_)));
    }

    // Also bad version and bad flags
    let mut bad_ver = valid.clone();
    bad_ver[8] = 99;
    assert!(matches!(
        PackedCsrGraph::access_rkyv_lz4(&bad_ver, 1024 * 1024),
        Err(AssetDbError::CorruptStore(_))
    ));
    let mut bad_flags = valid.clone();
    bad_flags[12] = 1;
    assert!(matches!(
        PackedCsrGraph::access_rkyv_lz4(&bad_flags, 1024 * 1024),
        Err(AssetDbError::CorruptStore(_))
    ));

    // 2. truncated_payload: every truncation from 0..valid.len() must return Err, never panic
    for trunc_len in 0..valid.len() {
        let slice = &valid[..trunc_len];
        let res = PackedCsrGraph::access_rkyv_lz4(slice, 1024 * 1024);
        assert!(
            matches!(res, Err(AssetDbError::CorruptStore(_))),
            "trunc_len={trunc_len} unexpectedly succeeded"
        );
    }

    // 3. tampered_rkyv_offsets: decompress valid payload, corrupt rkyv relative pointers & lengths,
    // re-compress into valid bsdc-rkyv-lz4 frame -> bytecheck MUST reject with 0 panics and 0 UB.
    let raw_rkyv = rkyv::to_bytes::<rkyv::rancor::Error>(&graph.to_snapshot()).unwrap();
    for offset in (0..raw_rkyv.len()).step_by(4) {
        let mut tampered = raw_rkyv.to_vec();
        // Flip high bits to craft out-of-bounds relative pointers / huge vec lengths / bad offsets
        tampered[offset] ^= 0x80;
        if offset + 3 < tampered.len() {
            tampered[offset + 3] ^= 0x7F;
        }
        let compressed = lz4_flex::block::compress(&tampered);
        let mut framed = Vec::with_capacity(BSDC_RKYV_LZ4_HEADER_LEN + compressed.len());
        framed.extend_from_slice(asset_db::BSDC_RKYV_LZ4_MAGIC);
        framed.extend_from_slice(&asset_db::BSDC_RKYV_LZ4_VERSION.to_le_bytes());
        framed.extend_from_slice(&0_u32.to_le_bytes());
        framed.extend_from_slice(&(tampered.len() as u64).to_le_bytes());
        framed.extend_from_slice(&compressed);

        // If tampering hit a data integer (not an offset), from_snapshot invariants must still hold or fail cleanly;
        // if it hit any rkyv offset/len/pointer, bytecheck rejects it immediately. Either way: 0 panics, 0 UB!
        if let Ok(arch) = PackedCsrGraph::access_rkyv_lz4(&framed, 1024 * 1024) {
            let snap = arch.deserialize().unwrap();
            let _ = PackedCsrGraph::from_snapshot(&snap);
        }
    }

    // Specifically tamper the root Vec offset in a String-containing DerivedIndexSnapshot to guarantee
    // rkyv::access bytecheck explicitly fails with CorruptStore.
    let idx_bytes = encode_rkyv_lz4(&asset_db::DerivedIndexSnapshot { entries: vec![] }).unwrap();
    let idx_raw = rkyv::to_bytes::<rkyv::rancor::Error>(&asset_db::DerivedIndexSnapshot {
        entries: vec![],
    })
    .unwrap();
    let mut bad_ptr = idx_raw.to_vec();
    // Corrupt the archived Vec relative pointer at the start of DerivedIndexSnapshot
    bad_ptr[0] = 0x7F;
    bad_ptr[1] = 0xFF;
    bad_ptr[2] = 0xFF;
    bad_ptr[3] = 0x7F;
    let comp_bad_ptr = lz4_flex::block::compress(&bad_ptr);
    let mut bad_frame = Vec::with_capacity(BSDC_RKYV_LZ4_HEADER_LEN + comp_bad_ptr.len());
    bad_frame.extend_from_slice(&idx_bytes[..16]);
    bad_frame.extend_from_slice(&(bad_ptr.len() as u64).to_le_bytes());
    bad_frame.extend_from_slice(&comp_bad_ptr);
    assert!(matches!(
        decode_rkyv_lz4_with_limit::<asset_db::DerivedIndexSnapshot>(&bad_frame, 1024 * 1024),
        Err(AssetDbError::CorruptStore(_))
    ));

    // 4. decompress_size_bomb_guard: malicious 16 GiB header on tiny payload MUST fail BEFORE allocating!
    let mut bomb = valid.clone();
    let malicious_size: u64 = 16 * 1024 * 1024 * 1024;
    bomb[16..24].copy_from_slice(&malicious_size.to_le_bytes());
    let err = PackedCsrGraph::access_rkyv_lz4(&bomb, 64 * 1024 * 1024)
        .err()
        .expect("16 GiB bomb header must be rejected");
    assert!(matches!(err, AssetDbError::CorruptStore(_)));

    // Also test malicious 4-byte LE size-prepended lz4_flex header claiming 4 GiB
    let mut lz4_bomb = Vec::new();
    lz4_bomb.extend_from_slice(&u32::MAX.to_le_bytes());
    lz4_bomb.extend_from_slice(&[0x00; 16]);
    let err2 = decompress_lz4_size_prepended_guarded(&lz4_bomb, 64 * 1024 * 1024)
        .expect_err("malicious lz4_flex size header must be rejected before allocation");
    assert!(matches!(err2, AssetDbError::CorruptStore(_)));
}
