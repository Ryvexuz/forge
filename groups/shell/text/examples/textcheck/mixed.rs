use std::collections::BTreeSet;

use text::bidi::itemize_runs;
use text::fallback::split_run_by_fallback;
use text::font::FontFace;
use text::shape::shape_run;

use super::paths::resolve_input_path;

pub fn run(args: &[String]) -> u8 {
    let mut file_arg: Option<String> = None;
    let mut fonts_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--file" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --file");
                    return 2;
                };
                file_arg = Some(v.clone());
            }
            "--fonts" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("missing value for --fonts");
                    return 2;
                };
                fonts_arg = Some(v.clone());
            }
            other => {
                eprintln!("unknown flag for mixed: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let (Some(file), Some(fonts_dir_arg)) = (file_arg, fonts_arg) else {
        eprintln!("usage: textcheck mixed --file <file> --fonts <folder>");
        return 2;
    };

    let file_path = resolve_input_path(&file);
    let fonts_dir = resolve_input_path(&fonts_dir_arg);
    let Ok(raw_text) = std::fs::read_to_string(&file_path) else {
        eprintln!("mixed paragraph file not found: {}", file_path.display());
        return 2;
    };
    let text = raw_text.trim();
    if text.is_empty() {
        eprintln!("mixed paragraph file is empty");
        return 2;
    }

    let fonts = match load_fonts_ordered(&fonts_dir) {
        Ok(f) if !f.is_empty() => f,
        Ok(_) => {
            eprintln!("no .ttf fonts in {}", fonts_dir.display());
            return 2;
        }
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };

    let runs = itemize_runs(text, None, false);
    let mut notdef = 0usize;
    let mut fonts_used = BTreeSet::new();
    let mut scripts_seen = Vec::new();

    for r in &runs {
        let sname = r.script.name();
        if !scripts_seen.contains(&sname) {
            scripts_seen.push(sname);
        }
        let slice = &text[r.byte_start..r.byte_end];
        let segs = split_run_by_fallback(&fonts, slice, 0, r.script, false, false);
        for (s, e, fid) in segs {
            fonts_used.insert(fid);
            let shaped = match shape_run(&fonts[fid], &slice[s..e], r.script, r.direction, &[]) {
                Ok(g) => g,
                Err(err) => {
                    eprintln!("shaping error: {err}");
                    return 1;
                }
            };
            for g in shaped {
                if g.glyph_id == 0 {
                    notdef += 1;
                }
            }
        }
    }

    let chars = text.chars().count();
    let run_count = runs.len();
    let fonts_count = fonts_used.len();
    println!(
        "mixed chars={chars} runs={run_count} notdef={notdef} scripts={} fonts_used={fonts_count}",
        scripts_seen.join(",")
    );

    if notdef == 0 && chars >= 60 && run_count >= 8 && fonts_count >= 4 {
        0
    } else {
        1
    }
}

pub fn load_fonts_ordered(dir: &std::path::Path) -> Result<Vec<FontFace>, String> {
    if !dir.is_dir() {
        return Err(format!("fonts directory not found: {}", dir.display()));
    }
    let preferred = [
        "latin_regular.ttf",
        "latin_bold.ttf",
        "arabic.ttf",
        "hebrew.ttf",
        "devanagari.ttf",
    ];
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| format!("failed to read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("ttf") {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();
    names.sort();

    let mut ordered = Vec::new();
    for p in preferred {
        if names.iter().any(|n| n == p) {
            ordered.push(p.to_string());
        }
    }
    for n in names {
        if !ordered.contains(&n) {
            ordered.push(n);
        }
    }

    let mut fonts = Vec::with_capacity(ordered.len());
    for name in ordered {
        let face = FontFace::from_file(&dir.join(&name)).map_err(|e| e.to_string())?;
        fonts.push(face);
    }
    Ok(fonts)
}
