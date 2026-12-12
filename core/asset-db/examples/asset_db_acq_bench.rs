use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use asset_db::{
    AssetDb, AssetKind, DEFAULT_MAX_DECOMPRESSED_BYTES, DerivedCache, DerivedKey, PackedCsrGraph,
    PackedCsrGraphSnapshot, ProvenanceRecord, encode_rkyv_lz4,
    sha256_hex,
};

struct CountingAlloc;

static ALLOC_CALLS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

// SAFETY: `CountingAlloc` delegates all allocation and deallocation calls directly to `System`.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc` invariants for `layout`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
            let sz = layout.size();
            ALLOC_BYTES.fetch_add(sz, Ordering::Relaxed);
            let cur = LIVE_BYTES.fetch_add(sz, Ordering::Relaxed) + sz;
            let mut peak = PEAK_LIVE_BYTES.load(Ordering::Relaxed);
            while cur > peak {
                match PEAK_LIVE_BYTES.compare_exchange_weak(
                    peak,
                    cur,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => peak = actual,
                }
            }
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` invariants for `ptr` and `layout`.
        unsafe { System.dealloc(ptr, layout) };
    }
}

fn measure<R, F: FnOnce() -> R>(f: F) -> (R, f64, usize, usize) {
    let base_live = LIVE_BYTES.load(Ordering::Relaxed);
    PEAK_LIVE_BYTES.store(base_live, Ordering::Relaxed);
    let calls0 = ALLOC_CALLS.load(Ordering::Relaxed);
    let t0 = Instant::now();
    let res = f();
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let calls = ALLOC_CALLS.load(Ordering::Relaxed).saturating_sub(calls0);
    let peak = PEAK_LIVE_BYTES.load(Ordering::Relaxed).saturating_sub(base_live);
    (res, ms, calls, peak)
}

fn dir_size_bytes(path: &std::path::Path) -> u64 {
    let mut sum = 0;
    if let Ok(rd) = std::fs::read_dir(path) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                sum += dir_size_bytes(&p);
            } else if let Ok(m) = entry.metadata() {
                sum += m.len();
            }
        }
    }
    sum
}

fn main() {
    let base = std::env::temp_dir().join(format!("asset_db_acq_bench_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    // 1. PackedCsrGraph (5,000 nodes, 20,000 edges): rkyv+lz4 vs raw AssetDb manifest store
    let n_nodes = 5_000usize;
    let mut db = AssetDb::new();
    let mut ids = Vec::with_capacity(n_nodes);
    for i in 0..n_nodes {
        let payload = format!("asset_payload_{i:05}_mesh_chunk_0000").into_bytes();
        ids.push(db.upsert(format!("mesh://{i:05}.bin"), AssetKind::Mesh, payload, BTreeMap::new()));
    }
    for i in 1..n_nodes {
        for k in 1..=4 {
            if i >= k {
                let _ = db.add_dependency(ids[i], ids[i - k]);
            }
        }
    }
    let csr = db.snapshot_packed_graph();

    let text_dir = base.join("text_store");
    let (_, write_text_ms, write_text_allocs, write_text_peak) =
        measure(|| db.save_to_dir(&text_dir).unwrap());
    let (_, read_text_ms, read_text_allocs, read_text_peak) =
        measure(|| AssetDb::load_from_dir(&text_dir).unwrap());
    let text_bytes = dir_size_bytes(&text_dir);

    let csr_path = base.join("graph.bsdc.lz4");
    let (_, write_rkyv_ms, write_rkyv_allocs, write_rkyv_peak) =
        measure(|| csr.save_rkyv_lz4(&csr_path).unwrap());
    let rkyv_bytes = std::fs::metadata(&csr_path).unwrap().len();
    let raw_rkyv_len = rkyv::to_bytes::<rkyv::rancor::Error>(&csr.to_snapshot()).unwrap().len();

    let (arch, read_zc_ms, read_zc_allocs, read_zc_peak) = measure(|| {
        let bytes = std::fs::read(&csr_path).unwrap();
        let a = PackedCsrGraph::access_rkyv_lz4(&bytes, DEFAULT_MAX_DECOMPRESSED_BYTES).unwrap();
        let _ = a.archived().unwrap().edge_count.to_native();
        a
    });
    drop(arch);

    let (_, read_full_ms, read_full_allocs, read_full_peak) =
        measure(|| PackedCsrGraph::load_rkyv_lz4(&csr_path).unwrap());

    println!("=== ASSET-DB PERSISTENCE BENCHMARK (5,000 nodes / ~20k edges) ===");
    println!(
        "text_manifest_store: write={write_text_ms:.3}ms (allocs={write_text_allocs}, peak={:.1}KB) | read={read_text_ms:.3}ms (allocs={read_text_allocs}, peak={:.1}KB) | disk={}B",
        write_text_peak as f64 / 1024.0,
        read_text_peak as f64 / 1024.0,
        text_bytes
    );
    println!(
        "bsdc_rkyv_lz4_csr  : write={write_rkyv_ms:.3}ms (allocs={write_rkyv_allocs}, peak={:.1}KB) | read_zero_copy={read_zc_ms:.3}ms (allocs={read_zc_allocs}, peak={:.1}KB) | read_full={read_full_ms:.3}ms (allocs={read_full_allocs}, peak={:.1}KB) | disk={}B (raw_rkyv={}B, ratio={:.2}x)",
        write_rkyv_peak as f64 / 1024.0,
        read_zc_peak as f64 / 1024.0,
        read_full_peak as f64 / 1024.0,
        rkyv_bytes,
        raw_rkyv_len,
        raw_rkyv_len as f64 / rkyv_bytes as f64
    );

    // 2. Derived blob (1 MiB structured CSR/index payload): raw blob vs bsdc-rkyv-lz4
    let mut cache_raw = DerivedCache::open(base.join("cache_raw")).unwrap();
    let mut cache_comp = DerivedCache::open(base.join("cache_comp")).unwrap();
    let big_snap = PackedCsrGraphSnapshot {
        n: 50_000,
        edge_count: 200_000,
        idx_to_id: (1..=50_000).collect(),
        fwd_offsets: (0..=50_000).map(|i| i * 4).collect(),
        fwd_edges: (0..200_000).map(|i| (i % 50_000) as u32).collect(),
        rev_offsets: (0..=50_000).map(|i| i * 4).collect(),
        rev_edges: (0..200_000).map(|i| (i % 50_000) as u32).collect(),
    };
    let raw_bytes = rkyv::to_bytes::<rkyv::rancor::Error>(&big_snap).unwrap();
    let key = DerivedKey::from_params(sha256_hex(b"big"), "csr_snap", b"v1").unwrap();
    let prov = ProvenanceRecord::new("bench", "1.0", "csr_snap", vec![], BTreeMap::new());

    let (_, w_raw_ms, _, w_raw_peak) =
        measure(|| cache_raw.put(key.clone(), &raw_bytes, prov.clone()).unwrap());
    let (_, r_raw_ms, _, r_raw_peak) = measure(|| cache_raw.get_bytes(&key).unwrap().unwrap());

    let (encoded_big, enc_ms, _, _) = measure(|| encode_rkyv_lz4(&big_snap).unwrap());
    let (_, w_lz4_ms, _, w_lz4_peak) =
        measure(|| cache_comp.put_rkyv_lz4(key.clone(), &big_snap, prov).unwrap());
    let (_, r_lz4_ms, _, r_lz4_peak) = measure(|| {
        let a = cache_comp
            .get_rkyv_lz4::<PackedCsrGraphSnapshot>(&key, DEFAULT_MAX_DECOMPRESSED_BYTES)
            .unwrap()
            .unwrap();
        let _ = a.archived().unwrap().edge_count.to_native();
        a
    });

    println!(
        "derived_blob_2MB   : raw_put={w_raw_ms:.3}ms (peak={:.1}KB) raw_get={r_raw_ms:.3}ms (peak={:.1}KB) raw_bytes={}",
        w_raw_peak as f64 / 1024.0,
        r_raw_peak as f64 / 1024.0,
        raw_bytes.len()
    );
    println!(
        "derived_rkyv_lz4   : encode={enc_ms:.3}ms put={w_lz4_ms:.3}ms (peak={:.1}KB) get_validate_zc={r_lz4_ms:.3}ms (peak={:.1}KB) compressed_bytes={} (ratio={:.2}x)",
        w_lz4_peak as f64 / 1024.0,
        r_lz4_peak as f64 / 1024.0,
        encoded_big.len(),
        raw_bytes.len() as f64 / encoded_big.len() as f64
    );

    let _ = std::fs::remove_dir_all(&base);
}
