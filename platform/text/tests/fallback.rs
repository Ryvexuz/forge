use std::collections::BTreeSet;
use std::path::Path;

use text::bidi::itemize_runs;
use text::fallback::{FontRegistry, split_run_by_fallback};
use text::font::FontFace;
use text::shape::shape_run;

fn load_all_fonts() -> Vec<FontFace> {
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
    .map(|name| FontFace::from_file(&dir.join(name)).unwrap())
    .collect()
}

#[test]
fn fallback_leaves_no_notdef() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts = load_all_fonts();
    let raw = std::fs::read_to_string(manifest.join("tests/fixtures/mixed_paragraph.txt")).unwrap();
    let text = raw.trim();

    let runs = itemize_runs(text, None, false);
    assert!(runs.len() >= 8);
    let mut used_fonts = BTreeSet::new();

    for r in &runs {
        let slice = &text[r.byte_start..r.byte_end];
        let segs = split_run_by_fallback(&fonts, slice, 0, r.script, false, false);
        assert!(!segs.is_empty());
        for (s, e, fid) in segs {
            used_fonts.insert(fid);
            let shaped = shape_run(&fonts[fid], &slice[s..e], r.script, r.direction, &[]).unwrap();
            assert!(!shaped.is_empty());
            for g in shaped {
                assert_ne!(
                    g.glyph_id, 0,
                    "unexpected .notdef glyph in mixed paragraph run {:?} (font {})",
                    &slice[s..e],
                    fonts[fid].family()
                );
            }
        }
    }

    assert!(used_fonts.len() >= 4);
}

#[test]
fn fallback_registry_respects_bold_preference() {
    let fonts = load_all_fonts();
    let reg = FontRegistry::new(fonts);
    let segs_reg = split_run_by_fallback(&reg.fonts, "Hello", 0, text::shape::ScriptTag::Latin, false, false);
    let segs_bold = split_run_by_fallback(&reg.fonts, "Hello", 0, text::shape::ScriptTag::Latin, true, false);
    assert_eq!(segs_reg[0].2, 0);
    assert_eq!(segs_bold[0].2, 1);
}
