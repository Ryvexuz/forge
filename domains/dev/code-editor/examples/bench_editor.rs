//! Benchmark for `code-editor` hot paths: opening/building a large 4 MB `TextBuffer`,
//! keystroke `replace`, `byte_to_line_col`, `CstEdit::from_replace`, `viewport_slice`,
//! and `Highlighter::rebuild_full` / `apply_edit`.

use std::hint::black_box;
use std::time::Instant;

use code_editor::{CstDocument, CstEdit, Highlighter, SyntaxLanguage, TextBuffer};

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
    let p99 = times_us[(iters * 99) / 100];
    println!("[{name:28}] min={min:8.1} us | med={med:8.1} us | p99={p99:8.1} us | chk={chk}");
}

fn main() {
    let chunk = include_str!("../../../../host/desktop-studio/src/lib.rs").replace("\r\n", "\n");
    // Repeat to ~4 MB (~120k lines)
    let reps = (4 * 1024 * 1024 / chunk.len()).max(1);
    let mut big = String::with_capacity(chunk.len() * reps);
    for _ in 0..reps {
        big.push_str(&chunk);
        big.push('\n');
    }
    println!(
        "bench_editor size={} bytes lines={}",
        big.len(),
        big.bytes().filter(|&b| b == b'\n').count() + 1
    );

    bench_fn("buffer_from_str_4mb", 9, || {
        let buf = TextBuffer::from_str(&big);
        buf.len_lines() ^ buf.len_chars()
    });

    let mut buf = TextBuffer::from_str(&big);
    let mid = buf.len_bytes() / 2;
    let mid = {
        let mut p = mid;
        while !buf.is_char_boundary(p) {
            p -= 1;
        }
        p
    };

    bench_fn("keystroke_replace_1000x", 15, || {
        let mut acc = 0usize;
        for i in 0..1000usize {
            if i % 2 == 0 {
                buf.replace(mid..mid, "x").unwrap();
            } else {
                buf.replace(mid..mid + 1, "").unwrap();
            }
            acc = acc.wrapping_add(buf.len_bytes());
        }
        acc
    });

    let total_bytes = buf.len_bytes();
    let probe_offsets: Vec<usize> = (0..1000usize)
        .map(|i| {
            let mut p = (i * 4099) % total_bytes;
            while !buf.is_char_boundary(p) {
                p = p.saturating_sub(1);
            }
            p
        })
        .collect();

    bench_fn("byte_to_line_col_1000x", 21, || {
        let mut acc = 0usize;
        for &p in &probe_offsets {
            let (l, c, u) = buf.byte_to_line_col(p).unwrap();
            acc = acc.wrapping_add(l ^ c ^ u);
        }
        acc
    });

    bench_fn("cst_edit_from_replace_1000x", 21, || {
        let mut acc = 0usize;
        for &p in &probe_offsets {
            let end = (p + 1).min(total_bytes);
            let end = if buf.is_char_boundary(end) { end } else { p };
            let e = CstEdit::from_replace(&buf, p..end, "abc").unwrap();
            acc = acc.wrapping_add(e.start_point.row ^ e.new_end_point.column);
        }
        acc
    });

    let mid_line = buf.len_lines() / 2;
    bench_fn("viewport_slice_60_lines", 51, || {
        let rows = buf.viewport_slice(mid_line, 60, 256).unwrap();
        rows.iter().map(|r| r.2.len()).sum()
    });

    let small_buf = TextBuffer::from_str(&chunk);
    let mut hl = Highlighter::new();
    bench_fn("hl_rebuild_full", 15, || {
        hl.rebuild_full(&small_buf).unwrap();
        hl.chunk_count()
    });

    let mut cst = CstDocument::new(SyntaxLanguage::Rust).unwrap();
    cst.parse_full(&small_buf).unwrap();
    bench_fn("cst_fold_ranges", 31, || {
        let folds = cst.fold_ranges();
        folds.len() ^ folds.last().map_or(0, |f| f.end_byte)
    });

    let vp_start = small_buf.line_start_byte(small_buf.len_lines() / 2).unwrap();
    let vp_end = small_buf
        .line_end_byte((small_buf.len_lines() / 2 + 60).min(small_buf.len_lines() - 1))
        .unwrap();
    bench_fn("cst_highlight_viewport_60l", 51, || {
        let spans = cst.highlight_range(&small_buf, vp_start, vp_end).unwrap();
        spans.len() ^ spans.last().map_or(0, |s| s.end)
    });
}
