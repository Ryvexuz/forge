use crate::fixtures::{
    generate_ordinary_lines, generate_single_long_line, GeneratedFixture, ScratchCleanup,
};
use code_editor::{
    build_viewport_snapshot, current_peak_memory_bytes, judge, nearest_rank_p99, sha256_bytes,
    Document, EditOp, EditorConfig, EditorError, Highlighter, MeasurementSample, Selection,
    Sha256, TextBuffer, ViewportRequest,
};
use std::time::Instant;

pub fn run(config: &EditorConfig) -> Result<(), EditorError> {
    let scratch_dir = std::env::temp_dir().join(format!("node210_editorcheck_{}", std::process::id()));
    std::fs::create_dir_all(&scratch_dir)?;
    let mut cleanup = ScratchCleanup::new(scratch_dir.clone());

    let ordinary = generate_ordinary_lines(&scratch_dir, config.file_bytes, config.seed)?;
    cleanup.track(ordinary.path.clone());
    let single_long = generate_single_long_line(&scratch_dir, config.file_bytes, config.seed)?;
    cleanup.track(single_long.path.clone());

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    println!(
        "NODE210 large telemetry: pkg_version={} os={} arch={} cpus={} file_bytes={} warmup={} measure={} cache_state=warm-os-file-cache rank_formula=ceil(0.99*N)",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        threads,
        config.file_bytes,
        config.warmup_edits,
        config.measure_edits
    );
    println!(
        "  fixture[{}]: bytes={} sha256={}",
        ordinary.kind, ordinary.byte_len, ordinary.sha256_hex
    );
    println!(
        "  fixture[{}]: bytes={} sha256={}",
        single_long.kind, single_long.byte_len, single_long.sha256_hex
    );

    let budget = config.budget();
    let cases = [
        (&ordinary, true, "ordinary-lines:highlight=enabled"),
        (&ordinary, false, "ordinary-lines:highlight=disabled"),
        (&single_long, true, "single-long-line:highlight=enabled"),
        (&single_long, false, "single-long-line:highlight=disabled"),
    ];

    let mut judgments = Vec::with_capacity(cases.len());
    for (fixture, hl_enabled, label) in cases {
        let sample = run_single_case(config, fixture, hl_enabled, label)?;
        let j = judge(&sample, &budget)?;
        let (warmup_p99, _) = nearest_rank_p99(&sample.warmup_edits_us)?;
        println!(
            "  case[{label}]: bytes={} open_ms={} warmup_p99_us={warmup_p99} edit_p99_us={} (rank={}/{}) max_stall_us={} peak_bytes={}",
            fixture.byte_len,
            j.open_ms,
            j.p99_us,
            j.p99_rank_1_based,
            j.count,
            j.max_stall_us,
            j.peak_bytes
        );
        judgments.push(j);
    }

    assert_eq!(judgments.len(), 4);
    println!("NODE210 large PASS");
    Ok(())
}

fn run_single_case(
    config: &EditorConfig,
    fixture: &GeneratedFixture,
    hl_enabled: bool,
    label: &str,
) -> Result<MeasurementSample, EditorError> {
    let open_start = Instant::now();
    let buf = TextBuffer::open_file(&fixture.path, config.file_limit_bytes)?;
    let mut doc = Document::new(buf, config);
    let mut hl = if hl_enabled {
        let mut h = Highlighter::new();
        h.rebuild_full(doc.buffer())?;
        Some(h)
    } else {
        None
    };

    let init_req = ViewportRequest::new(doc.revision(), 0, 40, 256, hl_enabled);
    let _init_vp = build_viewport_snapshot(&doc, hl.as_ref(), &init_req, config.host_frame_bytes)?;
    let open_ms = open_start.elapsed().as_millis() as u64;

    // Outside timed loop: verify full-file SHA-256 matches fixture and undo restores identical digest
    verify_full_hash_and_undo_restoration(&mut doc, hl.as_mut(), &fixture.sha256_hex)?;

    let mut last_rep: Option<(usize, usize, usize)> = None;
    let mut warmup_us = Vec::with_capacity(config.warmup_edits);
    for step in 0..config.warmup_edits {
        let us = perform_timed_step(
            config,
            &mut doc,
            hl.as_mut(),
            hl_enabled,
            step,
            &mut last_rep,
        )?;
        warmup_us.push(us);
    }

    let mut edit_us = Vec::with_capacity(config.measure_edits);
    let mut max_stall_us = 0u64;
    for step in 0..config.measure_edits {
        let us = perform_timed_step(
            config,
            &mut doc,
            hl.as_mut(),
            hl_enabled,
            config.warmup_edits + step,
            &mut last_rep,
        )?;
        max_stall_us = max_stall_us.max(us);
        edit_us.push(us);
    }

    let peak_bytes = current_peak_memory_bytes()?;

    Ok(MeasurementSample {
        label: label.to_string(),
        open_ms,
        warmup_edits_us: warmup_us,
        edit_samples_us: edit_us,
        max_stall_us,
        peak_bytes,
        frame_ack_us: None,
        require_frame_ack: false,
    })
}

fn perform_timed_step(
    config: &EditorConfig,
    doc: &mut Document,
    mut hl: Option<&mut Highlighter>,
    hl_enabled: bool,
    step: usize,
    last_rep: &mut Option<(usize, usize, usize)>,
) -> Result<u64, EditorError> {
    let t0 = Instant::now();
    let len = doc.buffer().len_bytes();
    let mid = floor_char_boundary(doc.buffer(), len / 2);
    let tail = floor_char_boundary(doc.buffer(), len.saturating_sub(64));

    let view_line = match step % 6 {
        0 => {
            // Insert at start
            doc.apply_edits(&[EditOp::new(0..0, "/*s*/ ")], None)?;
            if let Some(h) = hl.as_deref_mut() {
                h.apply_edit(doc.buffer(), 0, 0, 6)?;
            }
            *last_rep = Some((0, 0, 6));
            0usize
        }
        1 => {
            // Insert at middle
            doc.apply_edits(&[EditOp::new(mid..mid, "/*m*/ ")], None)?;
            if let Some(h) = hl.as_deref_mut() {
                h.apply_edit(doc.buffer(), mid, 0, 6)?;
            }
            *last_rep = Some((mid, 0, 6));
            doc.buffer().line_at_byte(mid)?
        }
        2 => {
            // Insert at end
            doc.apply_edits(&[EditOp::new(tail..tail, "/*e*/ ")], None)?;
            if let Some(h) = hl.as_deref_mut() {
                h.apply_edit(doc.buffer(), tail, 0, 6)?;
            }
            *last_rep = Some((tail, 0, 6));
            doc.buffer().line_at_byte(tail)?
        }
        3 => {
            // Selection replacement near middle
            let rep_end = floor_char_boundary(doc.buffer(), (mid + 6).min(doc.buffer().len_bytes()));
            let old_len = rep_end - mid;
            doc.apply_edits(&[EditOp::new(mid..rep_end, "/*r*/")], None)?;
            if let Some(h) = hl.as_deref_mut() {
                h.apply_edit(doc.buffer(), mid, old_len, 5)?;
            }
            *last_rep = Some((mid, old_len, 5));
            doc.buffer().line_at_byte(mid)?
        }
        4 => {
            // Undo previous edit
            doc.undo()?;
            if let (Some(h), Some((prev_start, prev_old, prev_new))) =
                (hl.as_deref_mut(), *last_rep)
            {
                h.apply_edit(doc.buffer(), prev_start, prev_new, prev_old)?;
            }
            *last_rep = None;
            doc.buffer().line_at_byte(mid.min(doc.buffer().len_bytes()))?
        }
        _ => {
            // Multi-cursor batch across start, middle, end
            let p0 = 0usize;
            let p1 = mid;
            let p2 = floor_char_boundary(doc.buffer(), doc.buffer().len_bytes().saturating_sub(32));
            let mut ops = vec![EditOp::new(p0..p0, "a")];
            let mut batch = vec![(p0, 0usize, 1usize)];
            if p1 > p0 + 8 && p2 > p1 + 8 {
                ops.push(EditOp::new(p1..p1, "b"));
                ops.push(EditOp::new(p2..p2, "c"));
                batch.push((p1, 0, 1));
                batch.push((p2, 0, 1));
            }
            doc.set_cursors(vec![Selection::caret(p0)])?;
            doc.apply_edits(&ops, None)?;
            if let Some(h) = hl.as_deref_mut() {
                h.apply_edits_batch(doc.buffer(), &batch)?;
            }
            0usize
        }
    };

    let req = ViewportRequest::new(doc.revision(), view_line, 24, 256, hl_enabled);
    let _vp = build_viewport_snapshot(doc, hl.as_deref(), &req, config.host_frame_bytes)?;

    Ok(t0.elapsed().as_micros() as u64)
}

fn floor_char_boundary(buf: &TextBuffer, mut pos: usize) -> usize {
    pos = pos.min(buf.len_bytes());
    while pos > 0 && !buf.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn verify_full_hash_and_undo_restoration(
    doc: &mut Document,
    hl: Option<&mut Highlighter>,
    expected_sha256: &str,
) -> Result<(), EditorError> {
    let initial_hash = hash_buffer_streaming(doc.buffer())?;
    if initial_hash != expected_sha256 {
        return Err(EditorError::IoError(format!(
            "loaded buffer sha256 {initial_hash} != fixture {expected_sha256}"
        )));
    }
    let check_pos = floor_char_boundary(doc.buffer(), doc.buffer().len_bytes() / 2);
    let before_slice = doc.buffer().slice_bytes(check_pos..(check_pos + 32).min(doc.buffer().len_bytes()))?;
    doc.apply_edits(&[EditOp::new(check_pos..check_pos, "/*check*/")], None)?;
    let mid_slice = doc.buffer().slice_bytes(check_pos..(check_pos + 9).min(doc.buffer().len_bytes()))?;
    if mid_slice != "/*check*/" {
        return Err(EditorError::IoError("edit verification mismatch".to_string()));
    }
    doc.undo()?;
    let after_slice = doc.buffer().slice_bytes(check_pos..(check_pos + 32).min(doc.buffer().len_bytes()))?;
    if after_slice != before_slice {
        return Err(EditorError::IoError("undo slice verification mismatch".to_string()));
    }
    let restored_hash = hash_buffer_streaming(doc.buffer())?;
    if restored_hash != expected_sha256 {
        return Err(EditorError::IoError(format!(
            "post-undo sha256 {restored_hash} != fixture {expected_sha256}"
        )));
    }
    if let Some(h) = hl {
        if h.total_bytes() != doc.buffer().len_bytes() {
            return Err(EditorError::HighlightError(
                "highlighter total_bytes mismatch after undo check".to_string(),
            ));
        }
    }
    Ok(())
}

fn hash_buffer_streaming(buf: &TextBuffer) -> Result<String, EditorError> {
    let mut hasher = Sha256::new();
    let len = buf.len_bytes();
    let mut off = 0usize;
    while off < len {
        let max_end = off.saturating_add(65_536).min(len);
        let (chunk, next) = buf.slice_bytes_capped(off, max_end)?;
        hasher.update(chunk.as_bytes());
        if next <= off {
            break;
        }
        off = next;
    }
    let _ = sha256_bytes(&[]);
    Ok(hasher.finalize_hex())
}
