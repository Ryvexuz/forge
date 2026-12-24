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

#[test]
fn lower_clip_inside_the_ink_preserves_the_visible_rows() {
    let face = FontFace::from_file(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts/latin_regular.ttf"),
    )
    .unwrap();
    let fonts = [face];
    let line = layout_text("Open", &[], &fonts, &LayoutOptions::default()).unwrap();
    let mut cache = GlyphCache::new(64);
    let background = 0xfff0f0f0;
    let mut render = |bottom| {
        let mut pixels = vec![background; 120 * 50];
        cache.draw_layout_into_bgra_u32(
            &line,
            &fonts,
            4.,
            4.,
            &mut pixels,
            120,
            50,
            [0, 0, 120, bottom],
        );
        pixels
    };
    let full = render(50);
    let ink_rows: Vec<_> = full
        .as_chunks::<120>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, row)| row.iter().any(|&p| p != background))
        .map(|(i, _)| i)
        .collect();
    assert!(ink_rows.len() > 1);
    let cut = ink_rows[0] + 1;
    let clipped = render(cut as i32);
    assert!(clipped[cut * 120..].iter().all(|&p| p == background));
    assert_eq!(
        &clipped[(cut - 1) * 120..cut * 120],
        &full[(cut - 1) * 120..cut * 120]
    );
}

#[test]
fn a_devanagari_mark_left_of_its_origin_survives_the_right_clip() {
    let face = FontFace::from_file(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fonts/devanagari.ttf"),
    )
    .unwrap();
    let mark_id = face.glyph_index('ं').unwrap();
    let fonts = [face];
    let line = layout_text("सं", &[], &fonts, &LayoutOptions::default()).unwrap();
    let mark = line.lines[0]
        .runs
        .iter()
        .flat_map(|r| &r.glyphs)
        .find(|g| g.glyph_id == mark_id)
        .unwrap();
    let cut = (24. + mark.x).round() as i32;
    assert!((1..80).contains(&cut));
    let mut base = line.clone();
    for run in &mut base.lines[0].runs {
        run.glyphs.retain(|g| g.glyph_id != mark_id);
    }
    let bg = 0xfff0f0f0;
    let mut cache = GlyphCache::new(64);
    let mut render = |layout: &TextLayout, right| {
        let mut pixels = vec![bg; 80 * 60];
        cache.draw_layout_into_bgra_u32(
            layout,
            &fonts,
            24.,
            10.,
            &mut pixels,
            80,
            60,
            [0, 0, right, 60],
        );
        pixels
    };
    let full = render(&line, 80);
    let bare = render(&base, 80);
    let clipped = render(&line, cut);
    let mut ink = 0;
    for (i, &p) in clipped.iter().enumerate() {
        if i % 80 < cut as usize {
            ink += usize::from(full[i] != bare[i]);
            assert_eq!(p, full[i], "pixel {i}");
        } else {
            assert_eq!(p, bg);
        }
    }
    assert!(ink > 0, "the mark must cover pixels left of its origin");
}

#[test]
fn offscreen_origins_do_not_wrap_or_write_outside_the_clip() {
    let fonts = fixture_fonts();
    let line = label("Save", &fonts, false, [255; 4], f32::INFINITY);
    let mut cache = GlyphCache::new(64);
    let bg = 0xff101820;
    let mut pixels = vec![bg; 80 * 32];
    for (x, y) in [
        (f32::MAX, 0.),
        (f32::MIN, 0.),
        (0., f32::MAX),
        (0., f32::MIN),
    ] {
        cache.draw_layout_into_bgra_u32(&line, &fonts, x, y, &mut pixels, 80, 32, [0, 0, 80, 32]);
        assert!(pixels.iter().all(|&p| p == bg));
    }
}
