use std::path::Path;

use text::doc::{Document, expected_seeded_line};
use text::font::FontFace;
use text::image::CoverageBuffer;
use text::viewport::Viewport;

fn load_fonts() -> Vec<FontFace> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = manifest.join("tests/fonts");
    [
        "latin_regular.ttf",
        "latin_bold.ttf",
        "arabic.ttf",
        "hebrew.ttf",
        "devanagari.ttf",
    ]
    .iter()
    .map(|f| FontFace::from_file(&dir.join(f)).unwrap())
    .collect()
}

#[test]
fn viewport_shapes_only_visible_lines() {
    let fonts = load_fonts();
    let doc = Document::generate_seeded(50_000, 7);
    let mut vp = Viewport::new(40, 16.0);
    let mut buf = CoverageBuffer::new(640, 480);

    let st1 = vp.render_frame(&doc, &fonts, 0, &mut buf, false).unwrap();
    assert_eq!(st1.visible_lines, 40);
    assert_eq!(st1.lines_shaped_now, 40);
    assert_eq!(vp.total_lines_shaped, 40);
    assert!(vp.shaped_max_per_frame <= 40);
    assert!(buf.data.iter().any(|&v| v > 0));

    // Re-rendering same scroll_top hits cache and shapes 0 additional lines.
    let st2 = vp.render_frame(&doc, &fonts, 0, &mut buf, false).unwrap();
    assert_eq!(st2.lines_shaped_now, 0);
    assert_eq!(st2.cache_hits, 40);

    // Jump deep into the document: still shapes only 40 visible lines, never 50,000.
    let st3 = vp.render_frame(&doc, &fonts, 25_000, &mut buf, false).unwrap();
    assert_eq!(st3.visible_lines, 40);
    assert_eq!(st3.lines_shaped_now, 40);
    assert_eq!(vp.total_lines_shaped, 80);
    assert!(vp.cached_line_count() <= vp.cache_capacity);
}

#[test]
fn viewport_fault_skip_line_detected_by_readback() {
    let doc = Document::generate_seeded(2500, 1);
    let vp = Viewport::new(60, 16.0);
    let vis_ok = vp.visible_lines(&doc, 980, false);
    assert!(vis_ok
        .iter()
        .all(|&(idx, s)| s == expected_seeded_line(idx, 1)));

    let vis_fault = vp.visible_lines(&doc, 980, true);
    let mismatches = vis_fault
        .iter()
        .filter(|&&(idx, s)| s != expected_seeded_line(idx, 1))
        .count();
    assert!(mismatches > 0);
}
