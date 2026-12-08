use std::path::Path;

use text::font::FontFace;
use text::layout::{LayoutOptions, StyleSpan, layout_text};

fn load_latin_fonts() -> Vec<FontFace> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = manifest.join("tests/fonts");
    vec![
        FontFace::from_file(&dir.join("latin_regular.ttf")).unwrap(),
        FontFace::from_file(&dir.join("latin_bold.ttf")).unwrap(),
    ]
}

#[test]
fn layout_wrap_known_breaks() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(manifest.join("tests/fixtures/layout_cases.txt")).unwrap();
    let fonts = load_latin_fonts();

    let mut tested = 0usize;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        tested += 1;
        let t_idx = line.find("text=").unwrap();
        let w_idx = line.find("max_width=").unwrap();
        let e_idx = line.find("expected_lines=").unwrap();
        let text = line[t_idx + 5..w_idx].trim().replace("\\n", "\n");
        let max_width: f32 = line[w_idx + 10..e_idx].trim().parse().unwrap();
        let exp_lines: usize = line[e_idx + 15..].trim().parse().unwrap();

        let opts = LayoutOptions {
            max_width,
            default_font_size_px: 20.0,
            ..LayoutOptions::default()
        };
        let laid = layout_text(&text, &[], &fonts, &opts).unwrap();
        assert_eq!(
            laid.lines.len(),
            exp_lines,
            "wrap mismatch for text={text:?} max_width={max_width}"
        );
    }
    assert!(tested >= 3);
}

#[test]
fn richtext_spans_split_runs() {
    let fonts = load_latin_fonts();
    let text = "Hello Bold Color";
    let spans = vec![
        StyleSpan {
            byte_start: 0,
            byte_end: 6,
            font_id: Some(0),
            font_size_px: 18.0,
            weight: 400,
            italic: false,
            color: [10, 10, 10, 255],
        },
        StyleSpan {
            byte_start: 6,
            byte_end: 11,
            font_id: Some(1),
            font_size_px: 28.0,
            weight: 700,
            italic: false,
            color: [200, 20, 20, 255],
        },
        StyleSpan {
            byte_start: 11,
            byte_end: text.len(),
            font_id: Some(0),
            font_size_px: 22.0,
            weight: 400,
            italic: false,
            color: [20, 80, 200, 255],
        },
    ];
    let opts = LayoutOptions {
        max_width: 800.0,
        ..LayoutOptions::default()
    };
    let laid = layout_text(text, &spans, &fonts, &opts).unwrap();
    assert_eq!(laid.lines.len(), 1);
    let runs = &laid.lines[0].runs;
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].font_id, 0);
    assert_eq!(runs[0].font_size_px, 18.0);
    assert_eq!(runs[0].color, [10, 10, 10, 255]);
    assert_eq!(runs[1].font_id, 1);
    assert_eq!(runs[1].font_size_px, 28.0);
    assert_eq!(runs[1].color, [200, 20, 20, 255]);
    assert_eq!(runs[2].font_id, 0);
    assert_eq!(runs[2].font_size_px, 22.0);
    assert_eq!(runs[2].color, [20, 80, 200, 255]);
}

#[test]
fn layout_rejects_out_of_bounds_span_and_empty_fonts() {
    let fonts = load_latin_fonts();
    let bad_span = StyleSpan::new(0, 999, 20.0, [0, 0, 0, 255]);
    assert!(layout_text("hi", &[bad_span], &fonts, &LayoutOptions::default()).is_err());
    assert!(layout_text("hi", &[], &[], &LayoutOptions::default()).is_err());
}
