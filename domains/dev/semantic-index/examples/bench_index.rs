//! Benchmark for `semantic-index` hot paths: `SuffixArray::build` + queries,
//! `SemanticIndex::build` (CST lowering + walk), and `RustWorkspaceIndex::load` +
//! `workspace_symbols` / `document_symbols`.

use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

use semantic_index::suffix_array::SuffixArray;
use semantic_index::{Lang, RustWorkspaceIndex, SemanticIndex};

fn bench_fn<F: FnMut() -> usize>(name: &str, iters: usize, mut f: F) {
    black_box(f());
    let mut times_us = Vec::with_capacity(iters);
    let mut chk = 0usize;
    for _ in 0..iters {
        let t0 = Instant::now();
        chk = chk.wrapping_add(black_box(f()));
        times_us.push(t0.elapsed().as_secs_f64() * 1e6);
    }
    times_us.sort_by(|a, b| a.total_cmp(b));
    let min = times_us[0];
    let med = times_us[iters / 2];
    let max = times_us[iters - 1];
    println!("[{name:28}] min={min:8.1} us | med={med:8.1} us | max={max:8.1} us | chk={chk}");
}

fn main() {
    let src = include_str!("../../../../host/desktop-studio/src/lib.rs");
    let mut sa_buf = Vec::with_capacity(200_000);
    while sa_buf.len() < 200_000 {
        sa_buf.extend_from_slice(src.as_bytes());
    }
    sa_buf.truncate(200_000);

    bench_fn("suffix_array_build_200kb", 5, || {
        let sa = SuffixArray::build(&sa_buf).unwrap();
        sa.count(b"pub fn ") ^ (sa.sa()[0] as usize)
    });

    let files = [("host/desktop-studio/src/lib.rs", src, Lang::Rust)];
    bench_fn("semantic_index_build_cst", 9, || {
        let idx = SemanticIndex::build(&files);
        idx.definitions.len() ^ idx.references.len()
    });

    // Load a realistic multi-file Rust crate in the workspace (`platform/game-audio`)
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../platform/game-audio");
    if crate_root.join("Cargo.toml").exists() {
        bench_fn("workspace_load_game_audio", 5, || {
            let ws = RustWorkspaceIndex::load(&crate_root).unwrap();
            ws.workspace_symbols("", 10_000).len()
        });
        let ws = RustWorkspaceIndex::load(&crate_root).unwrap();
        bench_fn("workspace_symbols_top20", 31, || {
            let mut acc = 0usize;
            for q in [
                "mix", "voice", "resamp", "convolv", "stream", "hrtf", "bus", "gain",
            ] {
                acc += ws.workspace_symbols(q, 20).len();
            }
            acc
        });
        bench_fn("document_symbols_all_files", 21, || {
            let mut acc = 0usize;
            for f in [
                "src/mixer.rs",
                "src/voice.rs",
                "src/hrtf.rs",
                "src/convolver.rs",
            ] {
                if let Ok(syms) = ws.document_symbols(f) {
                    acc += syms.len();
                }
            }
            acc
        });
    }
}
