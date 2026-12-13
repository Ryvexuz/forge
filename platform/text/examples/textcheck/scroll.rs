use std::time::Instant;

use text::doc::{Document, expected_seeded_line};
use text::image::CoverageBuffer;
use text::viewport::Viewport;

use super::alloc_stats::{peak_alloc_bytes, reset_peak_alloc};
use super::mixed::load_fonts_ordered;
use super::paths::resolve_input_path;

pub fn run(args: &[String]) -> u8 {
    let mut lines_arg: Option<String> = None;
    let mut frames_arg: Option<String> = None;
    let mut window_arg: Option<String> = None;
    let mut seed_arg: Option<String> = None;
    let mut max_p99_arg: Option<String> = None;
    let mut max_frame_arg: Option<String> = None;
    let mut max_heap_arg: Option<String> = None;
    let mut coverage_height = 720;
    let mut inject_fault: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lines" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --lines");
                    return 2;
                };
                lines_arg = Some(v.clone());
            }
            "--frames" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --frames");
                    return 2;
                };
                frames_arg = Some(v.clone());
            }
            "--window" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --window");
                    return 2;
                };
                window_arg = Some(v.clone());
            }
            "--seed" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --seed");
                    return 2;
                };
                seed_arg = Some(v.clone());
            }
            "--max-p99-ms" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --max-p99-ms");
                    return 2;
                };
                max_p99_arg = Some(v.clone());
            }
            "--max-frame-ms" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --max-frame-ms");
                    return 2;
                };
                max_frame_arg = Some(v.clone());
            }
            "--max-heap-mb" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --max-heap-mb");
                    return 2;
                };
                max_heap_arg = Some(v.clone());
            }
            "--coverage-height" => {
                i += 1;
                let Some(height @ 720..=16384) = args.get(i).and_then(|v| v.parse::<usize>().ok()) else {
                    eprintln!("--coverage-height requires a height between 720 and 16384");
                    return 2;
                };
                coverage_height = height;
            }
            "--inject-fault" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --inject-fault");
                    return 2;
                };
                inject_fault = Some(v.clone());
            }
            other => {
                eprintln!("unknown flag for scroll: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let (
        Some(lines_s),
        Some(frames_s),
        Some(window_s),
        Some(seed_s),
        Some(mp99_s),
        Some(mf_s),
        Some(mh_s),
    ) = (
        lines_arg,
        frames_arg,
        window_arg,
        seed_arg,
        max_p99_arg,
        max_frame_arg,
        max_heap_arg,
    )
    else {
        eprintln!(
            "usage: textcheck scroll --lines <n> --frames <n> --window <n> --seed <n> --max-p99-ms <x> --max-frame-ms <x> --max-heap-mb <n> [--coverage-height <pixels>] [--inject-fault <skip-line>]"
        );
        return 2;
    };

    let Ok(lines) = lines_s.parse::<usize>() else {
        eprintln!("invalid --lines: {lines_s}");
        return 2;
    };
    let Ok(frames) = frames_s.parse::<usize>() else {
        eprintln!("invalid --frames: {frames_s}");
        return 2;
    };
    let Ok(window) = window_s.parse::<usize>() else {
        eprintln!("invalid --window: {window_s}");
        return 2;
    };
    let Ok(seed) = seed_s.parse::<u64>() else {
        eprintln!("invalid --seed: {seed_s}");
        return 2;
    };
    let Ok(max_p99_ms) = mp99_s.parse::<f64>() else {
        eprintln!("invalid --max-p99-ms: {mp99_s}");
        return 2;
    };
    let Ok(max_frame_ms) = mf_s.parse::<f64>() else {
        eprintln!("invalid --max-frame-ms: {mf_s}");
        return 2;
    };
    let Ok(max_heap_mb) = mh_s.parse::<f64>() else {
        eprintln!("invalid --max-heap-mb: {mh_s}");
        return 2;
    };

    if lines == 0
        || frames == 0
        || window == 0
        || !max_p99_ms.is_finite()
        || !max_frame_ms.is_finite()
        || !max_heap_mb.is_finite()
    {
        eprintln!("invalid positive threshold or count");
        return 2;
    }

    let fault_skip_line = match inject_fault.as_deref() {
        None => false,
        Some("skip-line") => true,
        Some(other) => {
            eprintln!("unknown --inject-fault: {other}");
            return 2;
        }
    };

    let fonts_dir = resolve_input_path("tests/fonts");
    let fonts = match load_fonts_ordered(&fonts_dir) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            eprintln!("no fonts in {}", fonts_dir.display());
            return 2;
        }
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };

    reset_peak_alloc();
    let t_open = Instant::now();
    let doc = Document::generate_seeded(lines, seed);
    let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;

    let max_top = doc.line_count().saturating_sub(window);
    let mut positions = Vec::with_capacity(frames);
    let mut rng = seed ^ 0xA5A5_5A5A_1234_5678;

    let steady_count = (frames / 3).min(200);
    let jump_count = 5usize.min(frames.saturating_sub(steady_count));
    for f in 0..steady_count {
        positions.push((f * 3).min(max_top));
    }
    let jump_targets = [
        max_top / 2,
        max_top,
        max_top / 4,
        (max_top * 3) / 4,
        1000usize.min(max_top),
    ];
    for j in 0..jump_count {
        positions.push(jump_targets[j % jump_targets.len()]);
    }
    while positions.len() < frames {
        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let top = if max_top == 0 {
            0
        } else {
            ((rng >> 16) as usize) % (max_top + 1)
        };
        positions.push(top);
    }

    let mut viewport = Viewport::new(window, 16.0);
    // The historical 720p run shapes all requested rows but clips rows
    // below 720 px. At the default 20 px line height, 60 rows need 1200 px.
    let mut cov_buf = CoverageBuffer::new(1280, coverage_height);
    let rows_that_fit = coverage_height / viewport.line_height_px as usize;
    println!("coverage width=1280 height={coverage_height} full_row_capacity={rows_that_fit}");
    let mut frame_times_ms = Vec::with_capacity(frames);
    let mut verify_mismatches = 0usize;

    for &top in &positions {
        let t0 = Instant::now();
        if let Err(e) = viewport.render_frame(&doc, &fonts, top, &mut cov_buf, fault_skip_line) {
            eprintln!("frame render error: {e}");
            return 1;
        }
        let vis = viewport.visible_lines(&doc, top, fault_skip_line);
        let mut frame_bad = vis.len() != window.min(doc.line_count());
        for (slot, (row_idx, got_text)) in vis.into_iter().enumerate() {
            let exp_text = expected_seeded_line(row_idx, seed);
            if row_idx != top + slot || got_text != exp_text {
                frame_bad = true;
                break;
            }
        }
        if frame_bad {
            verify_mismatches += 1;
        }
        frame_times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    frame_times_ms.sort_by(|a, b| a.total_cmp(b));
    let p50_ms = percentile(&frame_times_ms, 0.50);
    let p99_ms = percentile(&frame_times_ms, 0.99);
    let max_ms = frame_times_ms.last().copied().unwrap_or(0.0);
    let peak_heap_mb = (peak_alloc_bytes() as f64) / (1024.0 * 1024.0);
    let shaped_max = viewport.shaped_max_per_frame;

    let passed = verify_mismatches == 0
        && p99_ms <= max_p99_ms
        && max_ms <= max_frame_ms
        && peak_heap_mb <= max_heap_mb
        && shaped_max <= window + 60
        && open_ms <= 10000.0;

    println!(
        "scroll lines={} frames={} window={} open_ms={:.2} p50_ms={:.2} p99_ms={:.2} max_ms={:.2} peak_heap_mb={:.2} shaped_max={} verify_mismatches={} result={}",
        lines,
        frames,
        window,
        open_ms,
        p50_ms,
        p99_ms,
        max_ms,
        peak_heap_mb,
        shaped_max,
        verify_mismatches,
        if passed { "PASS" } else { "FAIL" }
    );

    if passed { 0 } else { 1 }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).ceil() as usize;
    sorted[idx.min(sorted.len() - 1)]
}
