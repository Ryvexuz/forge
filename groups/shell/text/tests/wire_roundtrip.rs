use std::path::Path;

use text::font::FontFace;
use text::layout::{LayoutOptions, StyleSpan, layout_text};
use text::wire::{decode_layout, encode_layout};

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
fn wire_roundtrip_identical() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts = load_fonts();
    let mixed = std::fs::read_to_string(manifest.join("tests/fixtures/mixed_paragraph.txt"))
        .unwrap();
    let spans = vec![StyleSpan {
        byte_start: 0,
        byte_end: 6,
        font_id: Some(1),
        font_size_px: 26.0,
        weight: 700,
        italic: false,
        color: [180, 30, 30, 255],
    }];
    let laid = layout_text(
        mixed.trim(),
        &spans,
        &fonts,
        &LayoutOptions {
            max_width: 500.0,
            ..LayoutOptions::default()
        },
    )
    .unwrap();

    let encoded1 = encode_layout(&laid).unwrap();
    assert!(encoded1.starts_with("bwtext 1\n"));
    let decoded = decode_layout(&encoded1).unwrap();
    assert_eq!(decoded, laid);
    let encoded2 = encode_layout(&decoded).unwrap();
    assert_eq!(encoded1, encoded2);
}

#[test]
fn wire_rejects_bad_version_and_truncated_input() {
    assert!(decode_layout("").is_err());
    assert!(decode_layout("bwtext 2\nlayout 0 0 0\n").is_err());
    assert!(decode_layout("other 1\nlayout 0 0 0\n").is_err());
    assert!(decode_layout("bwtext 1\nlayout 10.0 20.0 1\n").is_err());
    assert!(decode_layout("bwtext 1\nlayout NaN 20.0 0\n").is_err());
}
