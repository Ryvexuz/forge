use std::collections::HashMap;
use std::path::Path;

use text::font::FontFace;
use text::shape::{FeatureSetting, ScriptTag, TextDirection, shape_run};

fn unescape(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next().unwrap() {
            'u' => {
                assert_eq!(chars.next(), Some('{'));
                let mut hex = String::new();
                while let Some(&nc) = chars.peek() {
                    chars.next();
                    if nc == '}' {
                        break;
                    }
                    hex.push(nc);
                }
                let cp = u32::from_str_radix(&hex, 16).unwrap();
                out.push(char::from_u32(cp).unwrap());
            }
            'n' => out.push('\n'),
            '\\' => out.push('\\'),
            other => panic!("unexpected escape \\{other}"),
        }
    }
    out
}

#[test]
fn shape_cases_match_fixture() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts_dir = manifest.join("tests/fonts");
    let raw = std::fs::read_to_string(manifest.join("tests/fixtures/shape_cases.txt")).unwrap();

    let mut cache: HashMap<String, FontFace> = HashMap::new();
    let mut count = 0usize;

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        count += 1;
        let map: HashMap<&str, &str> = line
            .split_ascii_whitespace()
            .filter_map(|t| t.split_once('='))
            .collect();
        assert_eq!(map.get("source").copied(), Some("spec_sfnt_builder"));
        let font_name = map["font"];
        let face = cache
            .entry(font_name.to_string())
            .or_insert_with(|| FontFace::from_file(&fonts_dir.join(font_name)).unwrap());
        let script = ScriptTag::from_name(map["script"]).unwrap();
        let dir = TextDirection::from_str_tag(map["dir"]).unwrap();
        let mut features = Vec::new();
        if map["features"] != "none" {
            for tok in map["features"].split(',') {
                if let Some(tag) = tok.strip_prefix('-') {
                    features.push(FeatureSetting::from_tag_str(tag, false).unwrap());
                } else {
                    features.push(FeatureSetting::from_tag_str(tok, true).unwrap());
                }
            }
        }
        let text = unescape(map["text"]);
        let expected: Vec<u16> = map["expected"]
            .split(',')
            .map(|s| s.parse::<u16>().unwrap())
            .collect();

        let shaped = shape_run(face, &text, script, dir, &features).unwrap();
        let got: Vec<u16> = shaped.iter().map(|g| g.glyph_id).collect();
        assert_eq!(
            got, expected,
            "shaping mismatch on case {}",
            map["case"]
        );
    }

    assert!(count >= 12, "expected >= 12 shaping cases, got {count}");
}

#[test]
fn liga_off_changes_glyph_count() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let font = FontFace::from_file(&manifest.join("tests/fonts/latin_regular.ttf")).unwrap();

    let with_liga = shape_run(&font, "office", ScriptTag::Latin, TextDirection::Ltr, &[]).unwrap();
    let no_liga = shape_run(
        &font,
        "office",
        ScriptTag::Latin,
        TextDirection::Ltr,
        &[FeatureSetting::new(*b"liga", false)],
    )
    .unwrap();

    assert_eq!(with_liga.len(), 4);
    assert_eq!(no_liga.len(), 6);
    assert!(with_liga.len() < no_liga.len());
}

#[test]
fn arabic_contextual_joining_and_lam_alef_distinct() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let font = FontFace::from_file(&manifest.join("tests/fonts/arabic.ttf")).unwrap();

    let isol = shape_run(&font, "\u{0628}", ScriptTag::Arabic, TextDirection::Rtl, &[]).unwrap();
    let joined = shape_run(
        &font,
        "\u{0628}\u{0628}\u{0628}",
        ScriptTag::Arabic,
        TextDirection::Rtl,
        &[],
    )
    .unwrap();
    assert_eq!(joined.len(), 3);
    let ids: Vec<u16> = joined.iter().map(|g| g.glyph_id).collect();
    assert_ne!(ids[0], ids[1]);
    assert_ne!(ids[1], ids[2]);
    assert_ne!(ids[0], ids[2]);
    assert!(!ids.contains(&isol[0].glyph_id));

    let lam_alef =
        shape_run(&font, "\u{0644}\u{0627}", ScriptTag::Arabic, TextDirection::Rtl, &[]).unwrap();
    assert_eq!(lam_alef.len(), 1);
}
