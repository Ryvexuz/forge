use std::path::{Component, Path, PathBuf};

/// Resolves an input path:
/// 1. If absolute, returns it directly.
/// 2. If relative, checks `cwd.join(rel)` first; if it exists, returns it.
/// 3. Falls back to `Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)`.
pub fn resolve_input_path(raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cand = cwd.join(p);
        if cand.exists() {
            return cand;
        }
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join(p)
}

/// Locates the Broadsword repository root (directory containing `scratch/` and `projects/forge`),
/// or falls back to `CARGO_MANIFEST_DIR` ancestors.
pub fn find_broadsword_root() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors() {
            if anc.join("projects").join("forge").is_dir() && anc.join("broadsword.toml").is_file() {
                return anc.to_path_buf();
            }
        }
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    for anc in manifest.ancestors() {
        if anc.join("projects").join("forge").is_dir() && anc.join("broadsword.toml").is_file() {
            return anc.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| manifest.to_path_buf())
}

/// Resolves `--dump <folder>` so outputs land under Broadsword root `scratch/`
/// (handling both `../../scratch/...` and `scratch/...` cleanly without escaping above repo root).
pub fn resolve_dump_dir(raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        return p.to_path_buf();
    }

    let root = find_broadsword_root();
    let scratch_root = root.join("scratch");

    // Collect normal components; if "scratch" appears after leading `..`, anchor at `root/scratch/...`.
    let comps: Vec<Component<'_>> = p.components().collect();
    if let Some(scratch_pos) = comps
        .iter()
        .position(|c| matches!(c, Component::Normal(s) if *s == "scratch"))
    {
        let mut out = scratch_root;
        for c in &comps[scratch_pos + 1..] {
            if let Component::Normal(s) = c {
                out.push(s);
            }
        }
        return out;
    }

    // Any other relative `--dump` path goes directly under Broadsword root `scratch/`.
    let mut out = scratch_root;
    for c in comps {
        if let Component::Normal(s) = c {
            out.push(s);
        }
    }
    out
}

/// Unescapes `\u{XXXX}`, `\n`, `\t`, `\\` sequences from fixture files.
pub fn unescape_fixture_text(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('u') => {
                if chars.next() != Some('{') {
                    return Err("expected '{' after \\u".to_string());
                }
                let mut hex = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => hex.push(c),
                        None => return Err("unterminated \\u{...}".to_string()),
                    }
                }
                let cp = u32::from_str_radix(&hex, 16)
                    .map_err(|_| format!("invalid hex in \\u{{{hex}}}"))?;
                let decoded = char::from_u32(cp)
                    .ok_or_else(|| format!("invalid Unicode scalar U+{cp:04X}"))?;
                out.push(decoded);
            }
            Some(other) => return Err(format!("unknown escape \\{other}")),
            None => return Err("trailing backslash".to_string()),
        }
    }
    Ok(out)
}
