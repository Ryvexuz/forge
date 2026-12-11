use code_editor::{
    full_highlight, CstDocument, CstEdit, Highlighter, SyntaxLanguage, TextBuffer,
};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let raw = include_str!("../../../../host/desktop-studio/src/lib.rs");
    let src = raw.replace("\r\n", "\n");
    let line_count = src.lines().count();
    let byte_len = src.len();

    // 1. BEFORE: lexical Highlighter full rebuild + single-keystroke apply_edit
    let mut lex_buf = TextBuffer::from_str(&src);
    let mut hl = Highlighter::new();
    let t_lex_full = Instant::now();
    hl.rebuild_full(&lex_buf).unwrap();
    let lex_full_ms = t_lex_full.elapsed().as_secs_f64() * 1e3;

    let t_lex_all = Instant::now();
    let spans = full_highlight(&lex_buf).unwrap();
    let lex_scan_ms = t_lex_all.elapsed().as_secs_f64() * 1e3;

    let edit_pos = src.len() / 2;
    let iters = 200;
    let mut lex_edit_us = Vec::with_capacity(iters);
    for i in 0..iters {
        let ch = if i % 2 == 0 { "x" } else { "" };
        let range = if ch.is_empty() {
            edit_pos..edit_pos + 1
        } else {
            edit_pos..edit_pos
        };
        let old_len = range.end - range.start;
        let new_len = ch.len();
        lex_buf.replace(range, ch).unwrap();
        let t = Instant::now();
        hl.apply_edit(&lex_buf, edit_pos, old_len, new_len).unwrap();
        lex_edit_us.push(t.elapsed().as_secs_f64() * 1e6);
    }
    let lex_edit_avg_us = lex_edit_us.iter().sum::<f64>() / iters as f64;

    // 2. AFTER: tree-sitter CstDocument full parse + single-keystroke Tree::edit incremental reparse
    let mut cst_buf = TextBuffer::from_str(&src);
    let mut cst = CstDocument::new(SyntaxLanguage::Rust).unwrap();
    let t_cst_full = Instant::now();
    cst.parse_full(&cst_buf).unwrap();
    let cst_full_ms = t_cst_full.elapsed().as_secs_f64() * 1e3;

    let t_fold = Instant::now();
    let folds = cst.fold_ranges();
    let fold_us = t_fold.elapsed().as_secs_f64() * 1e6;

    let t_vp = Instant::now();
    let vp_start = src.find("pub fn ").unwrap_or(0);
    let vp_end = (vp_start + 4096).min(cst_buf.len_bytes());
    let vp_spans = cst.highlight_range(&cst_buf, vp_start, vp_end).unwrap();
    let vp_us = t_vp.elapsed().as_secs_f64() * 1e6;

    // Warmup + measure single-keystroke CST incremental reparse
    let mut cst_edit_us = Vec::with_capacity(iters);
    for i in 0..iters {
        let ins = if i % 2 == 0 { "a" } else { "" };
        let range = if ins.is_empty() {
            edit_pos..edit_pos + 1
        } else {
            edit_pos..edit_pos
        };
        let cst_edit = CstEdit::from_replace(&cst_buf, range.clone(), ins).unwrap();
        cst_buf.replace(range, ins).unwrap();
        let t = Instant::now();
        cst.apply_edit(&cst_buf, cst_edit).unwrap();
        cst_edit_us.push(t.elapsed().as_secs_f64() * 1e6);
    }
    cst_edit_us.sort_by(f64::total_cmp);
    let cst_edit_avg_us = cst_edit_us.iter().sum::<f64>() / iters as f64;
    let cst_edit_p99_us = cst_edit_us[((iters as f64 * 0.99).ceil() as usize).saturating_sub(1)];

    black_box((spans.len(), vp_spans.len()));
    println!(
        "cst_bench file=host/desktop-studio/src/lib.rs lines={line_count} bytes={byte_len}"
    );
    println!(
        "BEFORE(lexical): rebuild_full={lex_full_ms:.3} ms full_highlight={lex_scan_ms:.3} ms apply_edit_avg={lex_edit_avg_us:.1} us spans={} folds=0 error_recovery=false",
        spans.len()
    );
    println!(
        "AFTER(tree-sitter): parse_full={cst_full_ms:.3} ms incremental_edit_avg={cst_edit_avg_us:.1} us incremental_edit_p99={cst_edit_p99_us:.1} us viewport_4kb_hl={vp_us:.1} us fold_extract={fold_us:.1} us folds={} has_errors={}",
        folds.len(),
        cst.has_errors()
    );
}
