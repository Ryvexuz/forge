use std::collections::BTreeMap;

use text::font::FontFace;

use super::paths::resolve_input_path;

pub fn run(args: &[String]) -> u8 {
    let mut dir: Option<String> = None;
    let mut facts_file: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("missing value for --dir");
                    return 2;
                };
                dir = Some(val.clone());
            }
            "--facts" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("missing value for --facts");
                    return 2;
                };
                facts_file = Some(val.clone());
            }
            other => {
                eprintln!("unknown flag for fonts: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let (Some(dir_arg), Some(facts_arg)) = (dir, facts_file) else {
        eprintln!("usage: textcheck fonts --dir <folder> --facts <file>");
        return 2;
    };

    let dir_path = resolve_input_path(&dir_arg);
    let facts_path = resolve_input_path(&facts_arg);
    if !dir_path.is_dir() {
        eprintln!("fonts directory not found: {}", dir_path.display());
        return 2;
    }
    let Ok(facts_text) = std::fs::read_to_string(&facts_path) else {
        eprintln!("facts file not found: {}", facts_path.display());
        return 2;
    };

    let mut ttf_files: Vec<String> = match std::fs::read_dir(&dir_path) {
        Ok(rd) => rd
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
            .collect(),
        Err(e) => {
            eprintln!("failed to read {}: {e}", dir_path.display());
            return 2;
        }
    };
    ttf_files.sort();

    let mut expected_map: BTreeMap<String, FactRow> = BTreeMap::new();
    for line in facts_text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match parse_fact_line(line) {
            Ok(row) => {
                expected_map.insert(row.file.clone(), row);
            }
            Err(e) => {
                eprintln!("invalid facts line '{line}': {e}");
                return 2;
            }
        }
    }

    if ttf_files.is_empty() || expected_map.is_empty() {
        println!("fonts total=0 mismatches=1");
        return 1;
    }

    let mut mismatches = 0usize;
    let mut total = 0usize;

    for (file_name, exp) in &expected_map {
        total += 1;
        let path = dir_path.join(file_name);
        let Ok(face) = FontFace::from_file(&path) else {
            println!(
                "fonts file={file_name} family=? units_per_em=0 glyphs=0 cmap_ok=0 facts=mismatch"
            );
            mismatches += 1;
            continue;
        };

        let mut cmap_ok = !exp.cmap.is_empty();
        for &(ch, exp_gid) in &exp.cmap {
            if face.glyph_index(ch) != Some(exp_gid) {
                cmap_ok = false;
            }
        }

        let facts_match = cmap_ok
            && face.family() == exp.family
            && face.units_per_em() == exp.units_per_em
            && face.num_glyphs() == exp.glyphs;

        if !facts_match {
            mismatches += 1;
        }
        println!(
            "fonts file={} family={} units_per_em={} glyphs={} cmap_ok={} facts={}",
            file_name,
            face.family(),
            face.units_per_em(),
            face.num_glyphs(),
            u8::from(cmap_ok),
            if facts_match { "match" } else { "mismatch" }
        );
    }

    if total != ttf_files.len() {
        eprintln!(
            "font file count mismatch: dir has {}, facts has {}",
            ttf_files.len(),
            total
        );
        mismatches += 1;
    }

    println!("fonts total={total} mismatches={mismatches}");
    if mismatches == 0 { 0 } else { 1 }
}

struct FactRow {
    file: String,
    family: String,
    units_per_em: u16,
    glyphs: u16,
    cmap: Vec<(char, u16)>,
}

fn parse_fact_line(line: &str) -> Result<FactRow, String> {
    let mut file = None;
    let mut family = None;
    let mut units_per_em = None;
    let mut glyphs = None;
    let mut cmap = Vec::new();

    for tok in line.split_ascii_whitespace() {
        let Some((k, v)) = tok.split_once('=') else {
            return Err(format!("missing '=' in {tok}"));
        };
        match k {
            "file" => file = Some(v.to_string()),
            "family" => family = Some(v.to_string()),
            "units_per_em" => {
                units_per_em = Some(v.parse::<u16>().map_err(|_| format!("bad upem: {v}"))?)
            }
            "glyphs" => {
                glyphs = Some(v.parse::<u16>().map_err(|_| format!("bad glyphs: {v}"))?)
            }
            "cmap" => {
                for pair in v.split(',') {
                    let Some((cp_s, gid_s)) = pair.split_once('=') else {
                        return Err(format!("bad cmap pair: {pair}"));
                    };
                    let hex = cp_s.strip_prefix("U+").ok_or_else(|| format!("bad cp: {cp_s}"))?;
                    let cp = u32::from_str_radix(hex, 16).map_err(|_| format!("bad hex: {hex}"))?;
                    let ch = char::from_u32(cp).ok_or_else(|| format!("bad char: {cp}"))?;
                    let gid = gid_s.parse::<u16>().map_err(|_| format!("bad gid: {gid_s}"))?;
                    cmap.push((ch, gid));
                }
            }
            _ => return Err(format!("unknown key {k}")),
        }
    }

    Ok(FactRow {
        file: file.ok_or("missing file")?,
        family: family.ok_or("missing family")?,
        units_per_em: units_per_em.ok_or("missing units_per_em")?,
        glyphs: glyphs.ok_or("missing glyphs")?,
        cmap,
    })
}
