use std::collections::HashMap;
use std::path::Path;

use text::bidi::{itemize_runs, resolve_bidi};
use text::shape::ScriptTag;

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
fn bidi_conformance_subset() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(manifest.join("tests/fixtures/bidi_subset.txt")).unwrap();

    let mut count = 0usize;
    for (idx, line) in raw.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        count += 1;
        let map: HashMap<&str, &str> = line
            .split_ascii_whitespace()
            .filter_map(|t| t.split_once('='))
            .collect();
        let para = match map["para"] {
            "auto" => None,
            "0" => Some(0),
            "1" => Some(1),
            other => panic!("bad para {other}"),
        };
        let text = unescape(map["text"]);
        let exp_levels: Vec<u8> = map["levels"]
            .split(',')
            .map(|s| s.parse::<u8>().unwrap())
            .collect();
        let exp_order: Vec<usize> = map["order"]
            .split(',')
            .map(|s| s.parse::<usize>().unwrap())
            .collect();

        let got = resolve_bidi(&text, para);
        assert_eq!(
            got.levels,
            exp_levels,
            "bidi levels mismatch at line {}: {text:?}",
            idx + 1
        );
        assert_eq!(
            got.visual_order,
            exp_order,
            "bidi visual order mismatch at line {}: {text:?}",
            idx + 1
        );
    }

    assert!(count >= 200, "expected >= 200 bidi vectors, got {count}");
}

#[test]
fn bidi_itemize_splits_scripts_and_reorders_rtl() {
    let text = "abc \u{05D0}\u{05D1} 123 \u{0633}\u{0644}\u{0627}\u{0645}";
    let runs = itemize_runs(text, None, false);
    assert!(runs.len() >= 4);
    assert!(runs.iter().any(|r| r.script == ScriptTag::Latin));
    assert!(runs.iter().any(|r| r.script == ScriptTag::Hebrew));
    assert!(runs.iter().any(|r| r.script == ScriptTag::Arabic));

    let fault_runs = itemize_runs(text, None, true);
    assert!(fault_runs.iter().all(|r| r.level == 0));
}
