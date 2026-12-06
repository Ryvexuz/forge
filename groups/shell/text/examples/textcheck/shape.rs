use std::collections::HashMap;
use std::path::PathBuf;

use text::font::FontFace;
use text::shape::{FeatureSetting, ScriptTag, TextDirection, shape_run};

use super::paths::{resolve_input_path, unescape_fixture_text};

pub fn run(args: &[String]) -> u8 {
    let mut cases_arg: Option<String> = None;
    let mut disable_feature: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--cases" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --cases");
                    return 2;
                };
                cases_arg = Some(v.clone());
            }
            "--disable-feature" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --disable-feature");
                    return 2;
                };
                disable_feature = Some(v.clone());
            }
            other => {
                eprintln!("unknown flag for shape: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let Some(cases_file) = cases_arg else {
        eprintln!("usage: textcheck shape --cases <file> [--disable-feature <tag>]");
        return 2;
    };

    let disabled_tag: Option<[u8; 4]> = match disable_feature {
        Some(ref t) => match FeatureSetting::from_tag_str(t, false) {
            Ok(fs) => Some(fs.tag),
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        },
        None => None,
    };

    let cases_path = resolve_input_path(&cases_file);
    let Ok(raw) = std::fs::read_to_string(&cases_path) else {
        eprintln!("cases file not found: {}", cases_path.display());
        return 2;
    };

    let fonts_dir = resolve_input_path("tests/fonts");
    if !fonts_dir.is_dir() {
        eprintln!("fonts dir not found: {}", fonts_dir.display());
        return 2;
    }

    let mut font_cache: HashMap<String, FontFace> = HashMap::new();
    let mut total = 0usize;
    let mut failed = 0usize;

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let case = match parse_shape_case(line) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("invalid shape case '{line}': {e}");
                return 2;
            }
        };
        total += 1;

        if !font_cache.contains_key(&case.font) {
            let fpath: PathBuf = fonts_dir.join(&case.font);
            let Ok(face) = FontFace::from_file(&fpath) else {
                eprintln!("missing font {}", fpath.display());
                return 2;
            };
            font_cache.insert(case.font.clone(), face);
        }
        let face = &font_cache[&case.font];

        let mut features = case.features.clone();
        if let Some(dtag) = disabled_tag {
            features.retain(|f| f.tag != dtag);
            features.push(FeatureSetting::new(dtag, false));
        }

        let shaped = match shape_run(face, &case.text, case.script, case.dir, &features) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("shape error on {}: {e}", case.name);
                failed += 1;
                continue;
            }
        };

        let got_ids: Vec<u16> = shaped.iter().map(|g| g.glyph_id).collect();
        let ids_match = got_ids == case.expected;
        if !ids_match {
            failed += 1;
        }
        println!(
            "shape case={} glyphs={} expected={} ids_match={} result={}",
            case.name,
            got_ids.len(),
            case.expected.len(),
            u8::from(ids_match),
            if ids_match { "PASS" } else { "FAIL" }
        );
    }

    if total == 0 {
        println!("shape total=0 failed=1");
        return 1;
    }

    println!("shape total={total} failed={failed}");
    if failed == 0 { 0 } else { 1 }
}

struct ShapeCase {
    name: String,
    font: String,
    script: ScriptTag,
    dir: TextDirection,
    features: Vec<FeatureSetting>,
    text: String,
    expected: Vec<u16>,
}

fn parse_shape_case(line: &str) -> Result<ShapeCase, String> {
    let mut name = None;
    let mut font = None;
    let mut script = None;
    let mut dir = None;
    let mut features = Vec::new();
    let mut text = None;
    let mut expected = None;
    let mut source = None;

    for tok in line.split_ascii_whitespace() {
        let Some((k, v)) = tok.split_once('=') else {
            return Err(format!("missing '=' in {tok}"));
        };
        match k {
            "case" => name = Some(v.to_string()),
            "font" => font = Some(v.to_string()),
            "script" => script = Some(ScriptTag::from_name(v).map_err(|e| e.to_string())?),
            "dir" => dir = Some(TextDirection::from_str_tag(v).map_err(|e| e.to_string())?),
            "features" => {
                if v != "none" {
                    for f in v.split(',') {
                        let (tag, enabled) = if let Some(rest) = f.strip_prefix('-') {
                            (rest, false)
                        } else if let Some(rest) = f.strip_prefix('+') {
                            (rest, true)
                        } else {
                            (f, true)
                        };
                        features.push(
                            FeatureSetting::from_tag_str(tag, enabled).map_err(|e| e.to_string())?,
                        );
                    }
                }
            }
            "text" => text = Some(unescape_fixture_text(v)?),
            "expected" => {
                let mut ids = Vec::new();
                for id_s in v.split(',') {
                    ids.push(id_s.parse::<u16>().map_err(|_| format!("bad glyph id: {id_s}"))?);
                }
                expected = Some(ids);
            }
            "source" => source = Some(v.to_string()),
            _ => return Err(format!("unknown key {k}")),
        }
    }

    if source.as_deref().unwrap_or("").is_empty() {
        return Err("missing source=".to_string());
    }

    Ok(ShapeCase {
        name: name.ok_or("missing case")?,
        font: font.ok_or("missing font")?,
        script: script.ok_or("missing script")?,
        dir: dir.ok_or("missing dir")?,
        features,
        text: text.ok_or("missing text")?,
        expected: expected.ok_or("missing expected")?,
    })
}
