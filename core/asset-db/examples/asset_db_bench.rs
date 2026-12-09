use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use asset_db::{DerivedCache, DerivedKey, ProvenanceRecord, sha256_hex};

static BENCH_SEQ: AtomicU64 = AtomicU64::new(1);

/// Deterministic 64 KiB-chunked pseudo-random byte stream to benchmark large-asset
/// streaming without holding multiple redundant copies in memory.
struct DeterministicStream {
    remaining: usize,
    state: u64,
}

impl DeterministicStream {
    fn new(size_bytes: usize, seed: u64) -> Self {
        Self {
            remaining: size_bytes,
            state: seed ^ 0x9e37_79b9_7f4a_7c15,
        }
    }
}

impl Read for DeterministicStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let n = buf.len().min(self.remaining);
        for chunk in buf[..n].chunks_mut(8) {
            // xorshift64*
            self.state ^= self.state >> 12;
            self.state ^= self.state << 25;
            self.state ^= self.state >> 27;
            let val = self.state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
            chunk.copy_from_slice(&val[..chunk.len()]);
        }
        self.remaining -= n;
        Ok(n)
    }
}

fn main() {
    let seq = BENCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let root: PathBuf = std::env::temp_dir().join(format!(
        "asset_db_bench_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&root);

    let artifact_size = 4 * 1024 * 1024; // 4 MiB per derived artifact
    let domains = ["render-engine", "game-engine", "cad-studio", "image-studio"];
    let artifacts = [
        ("mipmap_chain", 101u64),
        ("mikkt_tangents", 202u64),
        ("bvh_blob", 303u64),
        ("baked_lut", 404u64),
    ];

    let mut cache = DerivedCache::open(&root).expect("open bench cache");

    // Cold build: stream 4 artifacts x 4 MiB across 4 domains (16 logical entries = 64 MiB logical).
    // Each domain stores its own DerivedKey (domain param differs) while identical derived blobs deduplicate.
    let cold_start = Instant::now();
    let mut keys = Vec::new();
    for (transform_id, seed) in artifacts {
        let src_sha = sha256_hex(format!("source_{transform_id}_{seed}").as_bytes());
        for domain in domains {
            let params = format!("domain={domain};quality=high");
            let key = DerivedKey::from_params(&src_sha, transform_id, params.as_bytes()).unwrap();
            let prov = ProvenanceRecord::new(
                domain,
                "0.2.0",
                transform_id,
                vec![src_sha.clone()],
                BTreeMap::new(),
            );
            let mut stream = DeterministicStream::new(artifact_size, seed);
            cache.put_streaming(key.clone(), &mut stream, prov).unwrap();
            keys.push(key);
        }
    }
    let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;

    // Warm rebuild: query and verify all 16 entries from DerivedCache (hit path, 0 recompute).
    let warm_start = Instant::now();
    let mut sink = [0u8; 64 * 1024];
    let mut total_streamed_bytes = 0u64;
    for key in &keys {
        let mut reader = cache
            .open_verified_reader(key)
            .unwrap()
            .expect("warm cache hit");
        loop {
            let n = reader.read(&mut sink).unwrap();
            if n == 0 {
                break;
            }
            total_streamed_bytes += n as u64;
        }
    }
    let warm_ms = warm_start.elapsed().as_secs_f64() * 1000.0;

    let stats = cache.stats();
    let saved_pct = if stats.logical_bytes > 0 {
        (stats.dedup_saved_bytes as f64 / stats.logical_bytes as f64) * 100.0
    } else {
        0.0
    };
    let speedup = if warm_ms > 0.0 {
        cold_ms / warm_ms
    } else {
        0.0
    };

    println!(
        "asset_db_bench: entries={} unique_blobs={} logical_mib={:.2} physical_mib={:.2} saved_mib={:.2} ({:.1}%) streamed_mib={:.2} cold_ms={:.2} warm_ms={:.2} speedup={:.2}x",
        stats.entry_count,
        stats.unique_blob_count,
        stats.logical_bytes as f64 / (1024.0 * 1024.0),
        stats.physical_bytes as f64 / (1024.0 * 1024.0),
        stats.dedup_saved_bytes as f64 / (1024.0 * 1024.0),
        saved_pct,
        total_streamed_bytes as f64 / (1024.0 * 1024.0),
        cold_ms,
        warm_ms,
        speedup,
    );

    let _ = fs::remove_dir_all(&root);
}
