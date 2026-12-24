//! Host-sized labels through the engine with its multilingual test fonts.
//! Desktop Studio ships a smaller font set. These are committed Unicode strings,
//! independent of keyboard layout, IME composition and OS font availability.
use std::path::Path;
use text::{
    draw::GlyphCache,
    font::FontFace,
    layout::{LayoutOptions, StyleSpan, TextLayout, layout_text},
    shape::{ScriptTag, TextDirection},
    wire::{decode_layout, encode_layout},
};

fn fixture_fonts() -> Vec<FontFace> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts");
    [
        "latin_regular.ttf",
        "latin_bold.ttf",
        "arabic.ttf",
        "hebrew.ttf",
        "devanagari.ttf",
    ]
    .map(|name| FontFace::from_file(&path.join(name)).unwrap())
    .into()
}

// The shell pins face 0 at 11 px and face 1 at 18 px. Fallback must still
// resolve the missing glyphs inside such a span.
fn label(s: &str, fonts: &[FontFace], bold: bool, color: [u8; 4], max_width: f32) -> TextLayout {
    let size = if bold { 18. } else { 11. };
    let mut style = StyleSpan::new(0, s.len(), size, color);
    style.font_id = Some(usize::from(bold));
    style.weight = if bold { 700 } else { 400 };
    let layout = layout_text(
        s,
        &[style],
        fonts,
        &LayoutOptions {
            max_width,
            default_font_size_px: size,
            default_color: color,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        decode_layout(&encode_layout(&layout).unwrap()).unwrap(),
        layout
    );
    layout
}

#[test]
fn pinned_shell_faces_fall_back_by_script_with_visual_runs_and_logical_byte_offsets() {
    let fonts = fixture_fonts();
    let words = ["Open", "سلام", "שלום", "नमस्ते"];
    let text = words.join("\r\n");
    for bold in [false, true] {
        let layout = label(&text, &fonts, bold, [255; 4], f32::INFINITY);
        assert_eq!(layout.lines.len(), words.len());
        let scripts = [
            ScriptTag::Latin,
            ScriptTag::Arabic,
            ScriptTag::Hebrew,
            ScriptTag::Devanagari,
        ];
        let mut top = 0.;
        for (i, line) in layout.lines.iter().enumerate() {
            let word = words[i];
            assert_eq!(&text[line.byte_start..line.byte_end], word);
            assert!(line.width > 0. && line.width <= layout.width);
            assert!(line.baseline_y > top && line.baseline_y <= top + line.height);
            top += line.height;
            assert_eq!(line.runs.len(), 1, "{word}");
            let run = &line.runs[0];
            assert_eq!(run.font_id, [usize::from(bold), 2, 3, 4][i]);
            assert_eq!(run.script, scripts[i]);
            let rtl = matches!(i, 1 | 2);
            assert_eq!(
                run.direction,
                if rtl {
                    TextDirection::Rtl
                } else {
                    TextDirection::Ltr
                }
            );
            assert!(!run.glyphs.is_empty());
            for glyph in &run.glyphs {
                assert_ne!(glyph.glyph_id, 0, "{word}");
                let start = glyph.cluster as usize;
                assert!(
                    (line.byte_start..line.byte_end).contains(&start)
                        && text.is_char_boundary(start)
                );
            }
            if rtl {
                assert!(
                    run.glyphs
                        .windows(2)
                        .all(|pair| pair[0].cluster >= pair[1].cluster)
                );
                assert_eq!(run.glyphs.last().unwrap().cluster as usize, line.byte_start);
                assert!(run.glyphs[0].cluster as usize > line.byte_start);
            }
        }
        assert_eq!(layout.height, top);
    }
}

#[test]
fn unbroken_mixed_script_filename_wraps_without_losing_bytes_or_extension() {
    let fonts = fixture_fonts();
    let text = format!("{}{}.bssession", "Project".repeat(6), "שלום".repeat(12));
    let width = 120.;
    let layout = label(&text, &fonts, false, [255; 4], width);
    assert!(layout.lines.len() > 1);
    let mut next = 0;
    let mut shown = String::new();
    for line in layout.lines {
        assert_eq!(line.byte_start, next);
        assert!(line.byte_end > next && line.width > 0. && line.width <= width);
        shown.push_str(&text[next..line.byte_end]);
        next = line.byte_end;
        for glyph in line.runs.iter().flat_map(|r| &r.glyphs) {
            assert_ne!(glyph.glyph_id, 0);
            let byte = glyph.cluster as usize;
            assert!(
                (line.byte_start..line.byte_end).contains(&byte) && text.is_char_boundary(byte)
            );
        }
    }
    assert_eq!(shown, text);
}

#[test]
fn clipped_status_reuses_coverage_across_colors_without_overdrawing_its_neighbors() {
    const W: usize = 320;
    const H: usize = 40;
    let fonts = fixture_fonts();
    let text = "Save failed: שלום / سلام / नमस्ते.bssession";
    let mut cache = GlyphCache::new(256);
    let mut render_theme = |fg, bg| {
        let layout = label(text, &fonts, false, fg, f32::INFINITY);
        let render = |cache: &mut GlyphCache, clip| {
            let mut pixels = vec![bg; W * H];
            cache.draw_layout_into_bgra_u32(&layout, &fonts, 4., 8., &mut pixels, W, H, clip);
            pixels
        };
        let full = render(&mut cache, [0, 0, W as i32, H as i32]);
        let count = cache.len();
        assert!(count > 0);
        let clip = [35, 0, 154, H as i32];
        let partial = render(&mut cache, clip);
        assert_eq!(cache.len(), count);
        let mut visible = Vec::new();
        let mut outside = 0;
        for (i, (&actual, &reference)) in partial.iter().zip(&full).enumerate() {
            let x = (i % W) as i32;
            if (clip[0]..clip[2]).contains(&x) {
                assert_eq!(actual, reference, "pixel {i}");
                if actual != bg {
                    visible.push((i, actual));
                }
            } else {
                assert_eq!(actual, bg, "pixel {i}");
                outside += usize::from(reference != bg);
            }
        }
        assert!(!visible.is_empty() && outside > 0);
        (count, visible)
    };
    let (cached, ordinary) = render_theme([237, 242, 250, 255], 0xff192231);
    let (reused, contrast) = render_theme([255; 4], 0xff000000);
    assert_eq!(cached, reused);
    assert!(
        contrast
            .iter()
            .any(|&(i, p)| ordinary.iter().any(|&(j, q)| j == i && p != q))
    );
}
