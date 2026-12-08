use text::bidi::resolve_bidi;

use super::paths::{resolve_input_path, unescape_fixture_text};

pub fn run(args: &[String]) -> u8 {
    let mut file_arg: Option<String> = None;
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
            other => {
                eprintln!("unknown flag for bidi: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let Some(file) = file_arg else {
        eprintln!("usage: textcheck bidi --file <file>");
        return 2;
    };

    let path = resolve_input_path(&file);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        eprintln!("bidi fixture not found: {}", path.display());
        return 2;
    };

    let mut total = 0usize;
    let mut mismatches = 0usize;
    let mut levels_checked = 0usize;
    let mut order_checked = 0usize;

    for (line_no, raw_line) in raw.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let vec = match parse_bidi_line(line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("invalid bidi line {}: {e}", line_no + 1);
                return 2;
            }
        };
        total += 1;
        levels_checked += 1;
        order_checked += 1;

        let res = resolve_bidi(&vec.text, vec.para);
        if res.levels != vec.levels || res.visual_order != vec.order {
            mismatches += 1;
            println!(
                "bidi mismatch line={} expected_levels={:?} got_levels={:?} expected_order={:?} got_order={:?}",
                line_no + 1,
                vec.levels,
                res.levels,
                vec.order,
                res.visual_order
            );
        }
    }

    if total == 0 {
        println!("bidi total=0 mismatches=1 levels_checked=0 order_checked=0");
        return 1;
    }

    println!(
        "bidi total={total} mismatches={mismatches} levels_checked={levels_checked} order_checked={order_checked}"
    );
    if mismatches == 0 { 0 } else { 1 }
}

struct BidiVector {
    para: Option<u8>,
    text: String,
    levels: Vec<u8>,
    order: Vec<usize>,
}

fn parse_bidi_line(line: &str) -> Result<BidiVector, String> {
    let mut para = None;
    let mut text = None;
    let mut levels = None;
    let mut order = None;

    for tok in line.split_ascii_whitespace() {
        let Some((k, v)) = tok.split_once('=') else {
            return Err(format!("missing '=' in {tok}"));
        };
        match k {
            "para" => {
                para = Some(match v {
                    "auto" => None,
                    "0" => Some(0),
                    "1" => Some(1),
                    _ => return Err(format!("bad para={v}")),
                });
            }
            "text" => text = Some(unescape_fixture_text(v)?),
            "levels" => {
                let mut out = Vec::new();
                for s in v.split(',') {
                    out.push(s.parse::<u8>().map_err(|_| format!("bad level {s}"))?);
                }
                levels = Some(out);
            }
            "order" => {
                let mut out = Vec::new();
                for s in v.split(',') {
                    out.push(s.parse::<usize>().map_err(|_| format!("bad index {s}"))?);
                }
                order = Some(out);
            }
            "rules" => {}
            _ => return Err(format!("unknown key {k}")),
        }
    }

    Ok(BidiVector {
        para: para.ok_or("missing para")?,
        text: text.ok_or("missing text")?,
        levels: levels.ok_or("missing levels")?,
        order: order.ok_or("missing order")?,
    })
}
