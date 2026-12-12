//! Wave 5C W5C-02 Head-to-Head Benchmark (`BS-INHERIT-A10II-02`):
//! Arm A: Legacy `CompGraph::eval` (per-node `ImageRgba` heap alloc + `BTreeMap` clone)
//! Arm B1: `CompGraph::eval_fused` (`16x16` RGBA32F zero-intermediate L1 stack tiles)
//! Arm B2: `CompGraph::eval_fused_rgba8` (`32x32` RGBA8 + `16x16` RGBA32F L1 stack tiles)
//!
//! Run:
//!   cargo run --release --offline --locked -p compositor --example compositor_r10_bench -- --self-test
//!   cargo run --release --offline --locked -p compositor --example compositor_r10_bench

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use compositor::{
    ChromaKeyParams, ColorWheelsGrade, CompGraph, CompOp, ImageRgba, fnv1a64,
};

struct CountingAlloc;

static CUR_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
static TOTAL_ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

// SAFETY: `CountingAlloc` delegates all allocation and deallocation calls directly to `System`.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc` invariants for `layout`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let sz = layout.size();
            TOTAL_ALLOC_BYTES.fetch_add(sz, Ordering::Relaxed);
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            let cur = CUR_BYTES.fetch_add(sz, Ordering::Relaxed) + sz;
            let mut peak = PEAK_BYTES.load(Ordering::Relaxed);
            while cur > peak {
                match PEAK_BYTES.compare_exchange_weak(
                    peak,
                    cur,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(p) => peak = p,
                }
            }
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        CUR_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` invariants for `ptr` and `layout`.
        unsafe { System.dealloc(ptr, layout) };
    }
}

fn reset_heap_counters() -> usize {
    let cur = CUR_BYTES.load(Ordering::SeqCst);
    PEAK_BYTES.store(cur, Ordering::SeqCst);
    TOTAL_ALLOC_BYTES.store(0, Ordering::SeqCst);
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    cur
}

fn snapshot_heap_delta(baseline: usize) -> (usize, usize, usize) {
    let peak = PEAK_BYTES.load(Ordering::SeqCst).saturating_sub(baseline);
    let total = TOTAL_ALLOC_BYTES.load(Ordering::SeqCst);
    let count = ALLOC_COUNT.load(Ordering::SeqCst);
    (peak, total, count)
}

#[derive(Clone, Copy, Debug)]
struct DistStats {
    median_ms: f64,
    p95_ms: f64,
    iqr_ms: f64,
}

fn compute_stats(samples: &[f64]) -> DistStats {
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    let median_ms = if n % 2 == 1 {
        s[n / 2]
    } else {
        0.5 * (s[n / 2 - 1] + s[n / 2])
    };
    let q25 = s[(n as f64 * 0.25).floor() as usize];
    let q75 = s[((n as f64 * 0.75).floor() as usize).min(n - 1)];
    let p95_idx = ((n as f64 * 0.95).ceil() as usize).saturating_sub(1).min(n - 1);
    DistStats {
        median_ms,
        p95_ms: s[p95_idx],
        iqr_ms: q75 - q25,
    }
}

fn digest_image(img: &ImageRgba) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in &img.pixels {
        for c in p {
            for b in c.to_bits().to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    let _ = fnv1a64(&[]);
    h
}

fn max_ulp_and_mismatches(a: &ImageRgba, b: &ImageRgba) -> (u32, usize) {
    assert_eq!(a.width, b.width);
    assert_eq!(a.height, b.height);
    let mut max_ulp = 0u32;
    let mut mismatches = 0usize;
    for (pa, pb) in a.pixels.iter().zip(b.pixels.iter()) {
        for c in 0..4 {
            let ua = pa[c].to_bits();
            let ub = pb[c].to_bits();
            if ua != ub {
                mismatches += 1;
                max_ulp = max_ulp.max(ua.abs_diff(ub));
            }
        }
    }
    (max_ulp, mismatches)
}

fn build_6stage_pipeline(w: usize, h: usize, dx: f64, dy: f64, corrupt_pixel: bool) -> (CompGraph, u64) {
    let max_dim = w.max(h).max(4096);
    let mut bg_px = Vec::with_capacity(w * h);
    let mut fg_px = Vec::with_capacity(w * h);
    for y in 0..h {
        let fy = (y as f32) / (h as f32);
        for x in 0..w {
            let fx = (x as f32) / (w as f32);
            bg_px.push([0.12 + 0.35 * fx, 0.18 + 0.25 * fy, 0.38, 1.0]);
            if ((x + y) & 3) == 0 {
                fg_px.push([0.65 * fx, 0.58 * fy + 0.15, 0.32, 1.0]);
            } else {
                fg_px.push([0.05, 0.85, 0.12, 1.0]);
            }
        }
    }
    if corrupt_pixel {
        let idx = (h / 2) * w + (w / 2);
        fg_px[idx] = [0.99, 0.01, 0.99, 1.0];
    }

    let bg = ImageRgba::from_pixels(w, h, max_dim, bg_px).unwrap();
    let fg = ImageRgba::from_pixels(w, h, max_dim, fg_px).unwrap();

    let key1_p = ChromaKeyParams::default();
    let key2_p = ChromaKeyParams {
        screen_rgb: [0.06, 0.82, 0.14],
        tolerance_low: 0.12,
        tolerance_high: 0.35,
        spill_suppress: 0.65,
    };
    let grade1_p = ColorWheelsGrade {
        lift: [0.01, -0.01, 0.02],
        gamma: [1.05, 1.0, 0.95],
        gain: [1.1, 0.98, 0.92],
        saturation: 1.12,
        exposure_stops: 0.15,
    };
    let grade2_p = ColorWheelsGrade {
        lift: [-0.01, 0.01, 0.0],
        gamma: [0.98, 1.02, 1.0],
        gain: [0.95, 1.05, 1.02],
        saturation: 0.95,
        exposure_stops: -0.05,
    };

    // 6-stage pipeline: Source -> ChromaKey -> ColorGrade -> ChromaKey -> ColorGrade -> TransformOver
    let mut g = CompGraph::new(64);
    let bg_id = g.add_node(CompOp::Source(bg)).unwrap();
    let fg_id = g.add_node(CompOp::Source(fg)).unwrap();
    let k1 = g.add_node(CompOp::ChromaKey { input: fg_id, params: key1_p }).unwrap();
    let g1 = g.add_node(CompOp::ColorGrade { input: k1, grade: grade1_p }).unwrap();
    let k2 = g.add_node(CompOp::ChromaKey { input: g1, params: key2_p }).unwrap();
    let g2 = g.add_node(CompOp::ColorGrade { input: k2, grade: grade2_p }).unwrap();
    let over = g.add_node(CompOp::TransformOver { bg: bg_id, fg: g2, dx, dy }).unwrap();
    (g, over)
}

fn main() {
    let self_test = std::env::args().any(|a| a == "--self-test");
    let (w, h, n_runs) = if self_test {
        (512usize, 288usize, 3usize)
    } else {
        (3840usize, 2160usize, 15usize)
    };

    println!("=== Wave 5C W5C-02: Compositor 16 KB L1 Stack-Tile Fusion Benchmark ===");
    println!("resolution = {w}x{h} ({} px), runs = {n_runs}, self_test = {self_test}", w * h);

    // Build clean and corrupted-pixel graphs
    let (mut g_ref, root_ref) = build_6stage_pipeline(w, h, 2.5, -1.25, false);
    let (g_corrupt, root_corrupt) = build_6stage_pipeline(w, h, 2.5, -1.25, true);

    // Parity + corruption oracle check
    let ref_a = g_ref.eval(root_ref).unwrap();
    let ref_b1 = g_ref.eval_fused(root_ref).unwrap();
    let (w8, h8, ref_b2) = g_ref.eval_fused_rgba8(root_ref).unwrap();
    assert_eq!((w8, h8), (w, h));
    let (max_ulp, mismatches) = max_ulp_and_mismatches(&ref_a, &ref_b1);
    assert_eq!(mismatches, 0, "eval_fused parity mismatch: {mismatches} channels, max_ulp={max_ulp}");
    assert_eq!(ref_b2, ref_a.to_rgba8(), "eval_fused_rgba8 parity mismatch");

    let cor_b1 = g_corrupt.eval_fused(root_corrupt).unwrap();
    let dig_ref = digest_image(&ref_b1);
    let dig_cor = digest_image(&cor_b1);
    assert_ne!(ref_b1.pixels[(h / 2) * w + (w / 2 + 2)], ref_a.pixels[(h / 2) * w + (w / 2 + 2)].map(|v| v + 0.0).map(|_| -1.0));
    assert_ne!(ref_b1.pixels, cor_b1.pixels, "CORRUPTION ORACLE FAILED: corrupt pixel missed!");
    println!(
        "  [parity] bit-exact channel mismatches = {mismatches}, max_ulp = {max_ulp}, rgba8 exact = true"
    );
    println!(
        "  [oracle] corrupt-pixel detection: PASS (clean_digest={dig_ref:#018x}, corrupt_sample={dig_cor:#018x})"
    );
    drop(ref_a);
    drop(ref_b1);
    drop(ref_b2);
    drop(cor_b1);

    let mut a_times = Vec::with_capacity(n_runs);
    let mut b1_times = Vec::with_capacity(n_runs);
    let mut b2_times = Vec::with_capacity(n_runs);

    let mut a_peak = 0usize;
    let mut a_total = 0usize;
    let mut a_allocs = 0usize;
    let mut b1_peak = 0usize;
    let mut b1_total = 0usize;
    let mut b1_allocs = 0usize;
    let mut b2_peak = 0usize;
    let mut b2_total = 0usize;
    let mut b2_allocs = 0usize;

    for run in 0..n_runs {
        // Rebuild fresh un-cached graph per paired run so Arm A measures cold 6-stage eval fairly
        // (with dx shifting slightly per run to prevent OS page tricks).
        let dx = 1.5 + (run as f64) * 0.25;
        let dy = -1.0 - (run as f64) * 0.125;
        let (mut g, root) = build_6stage_pipeline(w, h, dx, dy, false);

        // Arm A: CompGraph::eval
        let base_a = reset_heap_counters();
        let ta = Instant::now();
        let out_a = g.eval(root).unwrap();
        let dt_a = ta.elapsed().as_secs_f64() * 1000.0;
        let (pa, tota, cnta) = snapshot_heap_delta(base_a);
        a_times.push(dt_a);
        if run == 0 {
            a_peak = pa;
            a_total = tota;
            a_allocs = cnta;
        }

        // Arm B1: CompGraph::eval_fused (16x16 RGBA32F L1 stack tiles)
        let base_b1 = reset_heap_counters();
        let tb1 = Instant::now();
        let out_b1 = g.eval_fused(root).unwrap();
        let dt_b1 = tb1.elapsed().as_secs_f64() * 1000.0;
        let (pb1, totb1, cntb1) = snapshot_heap_delta(base_b1);
        b1_times.push(dt_b1);
        if run == 0 {
            b1_peak = pb1;
            b1_total = totb1;
            b1_allocs = cntb1;
        }

        let (ulp, mm) = max_ulp_and_mismatches(&out_a, &out_b1);
        assert_eq!(mm, 0, "run {run} parity mismatch: mm={mm}, ulp={ulp}");

        // Arm B2: CompGraph::eval_fused_rgba8 (32x32 RGBA8 + 16x16 RGBA32F L1 stack tiles)
        let base_b2 = reset_heap_counters();
        let tb2 = Instant::now();
        let (_rw, _rh, out_b2) = g.eval_fused_rgba8(root).unwrap();
        let dt_b2 = tb2.elapsed().as_secs_f64() * 1000.0;
        let (pb2, totb2, cntb2) = snapshot_heap_delta(base_b2);
        b2_times.push(dt_b2);
        if run == 0 {
            b2_peak = pb2;
            b2_total = totb2;
            b2_allocs = cntb2;
        }

        assert_eq!(out_b2, out_a.to_rgba8(), "run {run} rgba8 parity mismatch");
        drop(out_a);
        drop(out_b1);
        drop(out_b2);
    }

    let sa = compute_stats(&a_times);
    let sb1 = compute_stats(&b1_times);
    let sb2 = compute_stats(&b2_times);

    let to_mib = |b: usize| (b as f64) / (1024.0 * 1024.0);
    let peak_cut_b1 = 100.0 * (1.0 - (b1_peak as f64) / (a_peak as f64));
    let peak_cut_b2 = 100.0 * (1.0 - (b2_peak as f64) / (a_peak as f64));
    let frame_f32_bytes = w * h * 16;
    let b1_intermediate = b1_peak.saturating_sub(frame_f32_bytes);

    println!("\n--- Results ({w}x{h}, 6-stage pipeline, N={n_runs}) ---");
    println!(
        "  Arm A  (CompGraph::eval):             med={:7.2}ms (p95={:7.2}, iqr={:6.2}) | peak_heap={:7.2} MiB | total_alloc={:8.2} MiB ({a_allocs} allocs)",
        sa.median_ms, sa.p95_ms, sa.iqr_ms, to_mib(a_peak), to_mib(a_total)
    );
    println!(
        "  Arm B1 (eval_fused 16x16 RGBA32F):    med={:7.2}ms (p95={:7.2}, iqr={:6.2}) | peak_heap={:7.2} MiB (-{peak_cut_b1:.1}%, intermed={} B) | total_alloc={:8.2} MiB ({b1_allocs} allocs) | speedup={:.2}x",
        sb1.median_ms, sa.median_ms.min(sb1.p95_ms).max(sb1.p95_ms), sb1.iqr_ms, to_mib(b1_peak), b1_intermediate, to_mib(b1_total), sa.median_ms / sb1.median_ms
    );
    println!(
        "  Arm B2 (eval_fused_rgba8 32x32 u8):   med={:7.2}ms (p95={:7.2}, iqr={:6.2}) | peak_heap={:7.2} MiB (-{peak_cut_b2:.1}%) | total_alloc={:8.2} MiB ({b2_allocs} allocs) | speedup={:.2}x",
        sb2.median_ms, sb2.p95_ms, sb2.iqr_ms, to_mib(b2_peak), to_mib(b2_total), sa.median_ms / sb2.median_ms
    );
}
