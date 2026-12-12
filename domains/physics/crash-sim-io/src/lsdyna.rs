pub use crash_sim_core::ls_deck::*;
use foundation::sha256::Sha256Hasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveKeyword {
    None,
    Title,
    Node,
    ElementShell,
    ElementBeam,
    ElementSolid,
    Part,
    SectionShell,
    MatElastic,
    Mat024,
    DefineCurve,
    ConstrainedSpotweld { with_id: bool },
    ElementMass,
    InitialVelocity { generation: bool },
    Include,
}

/// Validates and resolves an `*INCLUDE` path strictly inside `root_dir`.
/// Rejects absolute paths, Windows drive prefixes, `..` traversal, NUL bytes, and
/// canonical targets escaping `root_dir`.
pub fn validate_include_path(
    root_dir: &Path,
    current_file: &str,
    include_raw: &str,
) -> Result<PathBuf, LsDynaError> {
    let trimmed = include_raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: include_raw.to_string(),
            reason: "empty include path".to_string(),
        });
    }
    if trimmed.contains('\0') {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: include_raw.to_string(),
            reason: "NUL byte in include path".to_string(),
        });
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: trimmed.to_string(),
            reason: "leading path separator (absolute path forbidden)".to_string(),
        });
    }
    // Reject Windows drive prefixes (e.g. C:\foo or \\server\share)
    let normalized = trimmed.replace('\\', "/");
    if normalized.len() >= 2 && normalized.as_bytes()[1] == b':' {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: trimmed.to_string(),
            reason: "drive-letter path forbidden".to_string(),
        });
    }
    let rel = Path::new(&normalized);
    if rel.is_absolute() {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: trimmed.to_string(),
            reason: "absolute include path forbidden".to_string(),
        });
    }
    for comp in rel.components() {
        match comp {
            Component::ParentDir => {
                return Err(LsDynaError::IncludeTraversal {
                    file: current_file.to_string(),
                    include_path: trimmed.to_string(),
                    reason: "parent traversal (`..`) forbidden".to_string(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(LsDynaError::IncludeTraversal {
                    file: current_file.to_string(),
                    include_path: trimmed.to_string(),
                    reason: "root/prefix component forbidden".to_string(),
                });
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }

    let joined = root_dir.join(rel);
    let canon_root = fs::canonicalize(root_dir).map_err(|e| {
        LsDynaError::Io(format!("cannot canonicalize deck root {}: {e}", root_dir.display()))
    })?;
    let canon_target = fs::canonicalize(&joined).map_err(|e| {
        LsDynaError::Io(format!("cannot resolve include `{trimmed}` ({}): {e}", joined.display()))
    })?;
    if !canon_target.starts_with(&canon_root) {
        return Err(LsDynaError::IncludeTraversal {
            file: current_file.to_string(),
            include_path: trimmed.to_string(),
            reason: "resolved path escapes deck root directory".to_string(),
        });
    }
    Ok(canon_target)
}

/// Splits an LS-DYNA data card line into string fields, supporting comma-separated free format,
/// fixed-width columns (e.g. 8/10/16 chars), and whitespace-separated free format.
fn split_card_fields<'a>(line: &'a str, widths: &[usize]) -> Vec<&'a str> {
    if line.contains(',') {
        return line.split(',').map(str::trim).collect();
    }
    // Check if fixed-width slicing cleanly separates all non-empty tokens without splitting any token.
    if !widths.is_empty() && line.is_ascii() {
        let mut fixed_ok = true;
        let mut fields = Vec::with_capacity(widths.len());
        let bytes = line.as_bytes();
        let mut pos = 0usize;
        for &w in widths {
            if pos >= bytes.len() {
                fields.push("");
                continue;
            }
            let end = (pos + w).min(bytes.len());
            // If a non-whitespace character sits right across the boundary on BOTH sides,
            // fixed-width would cut a single token in half (unless it's a jammed exponent/sign).
            if end < bytes.len()
                && !bytes[end - 1].is_ascii_whitespace()
                && !bytes[end].is_ascii_whitespace()
                && bytes[end] != b'-'
                && bytes[end] != b'+'
            {
                fixed_ok = false;
                break;
            }
            fields.push(line[pos..end].trim());
            pos = end;
        }
        if fixed_ok {
            return fields;
        }
    }
    line.split_whitespace().collect()
}

fn parse_i64_field(
    fields: &[&str],
    idx: usize,
    default: Option<i64>,
    file: &str,
    line: usize,
    name: &str,
) -> Result<i64, LsDynaError> {
    let raw = fields.get(idx).copied().unwrap_or("").trim();
    if raw.is_empty() {
        if let Some(d) = default {
            return Ok(d);
        }
        return Err(LsDynaError::Parse {
            line,
            file: file.to_string(),
            reason: format!("missing integer field `{name}`"),
        });
    }
    raw.parse::<i64>().map_err(|_| LsDynaError::Parse {
        line,
        file: file.to_string(),
        reason: format!("invalid integer `{raw}` for `{name}`"),
    })
}

fn parse_f64_field(
    fields: &[&str],
    idx: usize,
    default: Option<f64>,
    file: &str,
    line: usize,
    name: &str,
) -> Result<f64, LsDynaError> {
    let raw = fields.get(idx).copied().unwrap_or("").trim();
    if raw.is_empty() {
        if let Some(d) = default {
            return Ok(d);
        }
        return Err(LsDynaError::Parse {
            line,
            file: file.to_string(),
            reason: format!("missing float field `{name}`"),
        });
    }
    // Support FORTRAN `D`/`d` exponent notation and compact `1.23-4` LS-DYNA floats
    let normalized = normalize_dyna_float(raw);
    let val = normalized.parse::<f64>().map_err(|_| LsDynaError::Parse {
        line,
        file: file.to_string(),
        reason: format!("invalid float `{raw}` for `{name}`"),
    })?;
    if !val.is_finite() {
        return Err(LsDynaError::Parse {
            line,
            file: file.to_string(),
            reason: format!("non-finite float `{raw}` for `{name}`"),
        });
    }
    Ok(val)
}

fn normalize_dyna_float(raw: &str) -> String {
    let s = raw.trim();
    if s.contains('D') || s.contains('d') {
        return s.replace(['D', 'd'], "E");
    }
    s.to_string()
}

struct ParseAccumulator {
    title: String,
    nodes: Vec<LsNode>,
    shells: Vec<LsShellElement>,
    beams: Vec<LsBeamElement>,
    solids: Vec<LsSolidElement>,
    parts: Vec<LsPart>,
    sections_shell: Vec<LsSectionShell>,
    materials: Vec<LsMaterial>,
    curves: Vec<LsCurve>,
    spotwelds: Vec<LsSpotWeld>,
    mass_elements: Vec<LsMassElement>,
    initial_velocities: Vec<LsInitialVelocity>,
    source_files: Vec<String>,
    hasher: Sha256Hasher,
}

impl ParseAccumulator {
    fn new() -> Self {
        Self {
            title: String::new(),
            nodes: Vec::new(),
            shells: Vec::new(),
            beams: Vec::new(),
            solids: Vec::new(),
            parts: Vec::new(),
            sections_shell: Vec::new(),
            materials: Vec::new(),
            curves: Vec::new(),
            spotwelds: Vec::new(),
            mass_elements: Vec::new(),
            initial_velocities: Vec::new(),
            source_files: Vec::new(),
            hasher: Sha256Hasher::new(),
        }
    }
}

/// Parses an in-memory LS-DYNA `.k` keyword string (any `*INCLUDE` is rejected for safety
/// because there is no root directory).
pub fn parse_k_str(text: &str) -> Result<LsDynaDeck, LsDynaError> {
    let mut acc = ParseAccumulator::new();
    let mut active_stack = HashSet::new();
    parse_single_source("<memory>", text, None, &mut active_stack, 0, &mut acc)?;
    let hash = acc.hasher.finalize_hex();
    Ok(LsDynaDeck {
        title: acc.title,
        nodes: acc.nodes,
        shells: acc.shells,
        beams: acc.beams,
        solids: acc.solids,
        parts: acc.parts,
        sections_shell: acc.sections_shell,
        materials: acc.materials,
        curves: acc.curves,
        spotwelds: acc.spotwelds,
        mass_elements: acc.mass_elements,
        initial_velocities: acc.initial_velocities,
        source_files: acc.source_files,
        sha256_hex: hash,
    })
}

/// Loads an LS-DYNA `.k` deck from disk, resolving `*INCLUDE` files strictly within the
/// main deck's parent directory.
pub fn load_k_deck(path: impl AsRef<Path>) -> Result<LsDynaDeck, LsDynaError> {
    let path = path.as_ref();
    let root_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_root = fs::canonicalize(root_dir).map_err(|e| {
        LsDynaError::Io(format!("cannot access deck directory {}: {e}", root_dir.display()))
    })?;
    let canon_main = fs::canonicalize(path)
        .map_err(|e| LsDynaError::Io(format!("cannot read {}: {e}", path.display())))?;
    let text = fs::read_to_string(&canon_main)
        .map_err(|e| LsDynaError::Io(format!("cannot read {}: {e}", canon_main.display())))?;
    let file_label = canon_main
        .strip_prefix(&canon_root)
        .unwrap_or(&canon_main)
        .to_string_lossy()
        .replace('\\', "/");

    let mut acc = ParseAccumulator::new();
    let mut active_stack = HashSet::new();
    active_stack.insert(canon_main.clone());
    parse_single_source(
        &file_label,
        &text,
        Some(&canon_root),
        &mut active_stack,
        0,
        &mut acc,
    )?;
    let hash = acc.hasher.finalize_hex();
    Ok(LsDynaDeck {
        title: acc.title,
        nodes: acc.nodes,
        shells: acc.shells,
        beams: acc.beams,
        solids: acc.solids,
        parts: acc.parts,
        sections_shell: acc.sections_shell,
        materials: acc.materials,
        curves: acc.curves,
        spotwelds: acc.spotwelds,
        mass_elements: acc.mass_elements,
        initial_velocities: acc.initial_velocities,
        source_files: acc.source_files,
        sha256_hex: hash,
    })
}

fn parse_single_source(
    file_label: &str,
    text: &str,
    root_dir: Option<&Path>,
    active_stack: &mut HashSet<PathBuf>,
    depth: usize,
    acc: &mut ParseAccumulator,
) -> Result<(), LsDynaError> {
    if depth > 16 {
        return Err(LsDynaError::IncludeCycle {
            include_path: format!("{file_label} (depth > 16)"),
        });
    }
    acc.source_files.push(file_label.to_string());
    acc.hasher.update(file_label.as_bytes());
    acc.hasher.update(b"\n");
    acc.hasher.update(text.as_bytes());

    let mut mode = ActiveKeyword::None;
    let mut card_buf: Vec<(usize, String)> = Vec::new();
    let mut current_curve: Option<LsCurve> = None;

    let flush_curve = |current_curve: &mut Option<LsCurve>, acc: &mut ParseAccumulator| {
        if let Some(c) = current_curve.take() {
            acc.curves.push(c);
        }
    };

    for (zero_idx, raw_line) in text.lines().enumerate() {
        let line_no = zero_idx + 1;
        let line_trimmed = raw_line.trim_end_matches('\r');
        let stripped = line_trimmed.trim();
        if stripped.is_empty() || stripped.starts_with('$') {
            continue;
        }
        if let Some(kw_raw) = stripped.strip_prefix('*') {
            // Flush incomplete multi-card material/solid if transitioning keywords
            flush_pending_card(mode, &mut card_buf, file_label, acc)?;
            flush_curve(&mut current_curve, acc);

            let kw = kw_raw.trim().to_ascii_uppercase();
            mode = if kw == "KEYWORD" || kw == "END" || kw.starts_with("COMMENT") {
                ActiveKeyword::None
            } else if kw == "TITLE" {
                ActiveKeyword::Title
            } else if kw == "NODE" || kw.starts_with("NODE_") {
                ActiveKeyword::Node
            } else if kw == "ELEMENT_SHELL" || kw.starts_with("ELEMENT_SHELL_") {
                ActiveKeyword::ElementShell
            } else if kw == "ELEMENT_BEAM" || kw.starts_with("ELEMENT_BEAM_") {
                ActiveKeyword::ElementBeam
            } else if kw == "ELEMENT_SOLID" || kw.starts_with("ELEMENT_SOLID_") {
                ActiveKeyword::ElementSolid
            } else if kw == "PART" || kw.starts_with("PART_") {
                ActiveKeyword::Part
            } else if kw == "SECTION_SHELL" || kw.starts_with("SECTION_SHELL_") {
                ActiveKeyword::SectionShell
            } else if kw == "MAT_ELASTIC" || kw == "MAT_001" || kw.starts_with("MAT_ELASTIC_") {
                ActiveKeyword::MatElastic
            } else if kw == "MAT_PIECEWISE_LINEAR_PLASTICITY"
                || kw == "MAT_024"
                || kw.starts_with("MAT_PIECEWISE_LINEAR_PLASTICITY_")
            {
                ActiveKeyword::Mat024
            } else if kw == "DEFINE_CURVE" || kw.starts_with("DEFINE_CURVE_") {
                ActiveKeyword::DefineCurve
            } else if kw == "CONSTRAINED_SPOTWELD_ID" || kw == "CONSTRAINED_SPOTWELD_TITLE" {
                ActiveKeyword::ConstrainedSpotweld { with_id: true }
            } else if kw == "CONSTRAINED_SPOTWELD" {
                ActiveKeyword::ConstrainedSpotweld { with_id: false }
            } else if kw == "ELEMENT_MASS" || kw.starts_with("ELEMENT_MASS_") {
                ActiveKeyword::ElementMass
            } else if kw == "INITIAL_VELOCITY_GENERATION" {
                ActiveKeyword::InitialVelocity { generation: true }
            } else if kw == "INITIAL_VELOCITY" || kw.starts_with("INITIAL_VELOCITY_") {
                ActiveKeyword::InitialVelocity { generation: false }
            } else if kw == "INCLUDE" {
                ActiveKeyword::Include
            } else {
                ActiveKeyword::None
            };
            continue;
        }

        match mode {
            ActiveKeyword::None => {}
            ActiveKeyword::Title => {
                if acc.title.is_empty() {
                    acc.title = stripped.to_string();
                }
            }
            ActiveKeyword::Include => {
                let root = root_dir.ok_or_else(|| LsDynaError::IncludeTraversal {
                    file: file_label.to_string(),
                    include_path: stripped.to_string(),
                    reason: "*INCLUDE is forbidden for in-memory decks without a root directory"
                        .to_string(),
                })?;
                let target = validate_include_path(root, file_label, stripped)?;
                if !active_stack.insert(target.clone()) {
                    return Err(LsDynaError::IncludeCycle {
                        include_path: stripped.to_string(),
                    });
                }
                let inc_text = fs::read_to_string(&target).map_err(|e| {
                    LsDynaError::Io(format!("cannot read include `{stripped}`: {e}"))
                })?;
                let rel_label = target
                    .strip_prefix(root)
                    .unwrap_or(&target)
                    .to_string_lossy()
                    .replace('\\', "/");
                parse_single_source(
                    &rel_label,
                    &inc_text,
                    Some(root),
                    active_stack,
                    depth + 1,
                    acc,
                )?;
                active_stack.remove(&target);
            }
            ActiveKeyword::Node => {
                let fields = split_card_fields(line_trimmed, &[8, 16, 16, 16, 8, 8]);
                let nid = parse_i64_field(&fields, 0, None, file_label, line_no, "NID")?;
                let x = parse_f64_field(&fields, 1, Some(0.0), file_label, line_no, "X")?;
                let y = parse_f64_field(&fields, 2, Some(0.0), file_label, line_no, "Y")?;
                let z = parse_f64_field(&fields, 3, Some(0.0), file_label, line_no, "Z")?;
                let tc = parse_i64_field(&fields, 4, Some(0), file_label, line_no, "TC")?
                    .clamp(0, 7) as u8;
                let rc = parse_i64_field(&fields, 5, Some(0), file_label, line_no, "RC")?
                    .clamp(0, 7) as u8;
                acc.nodes.push(LsNode {
                    nid,
                    pos: [x, y, z],
                    tc,
                    rc,
                });
            }
            ActiveKeyword::ElementShell => {
                let fields = split_card_fields(line_trimmed, &[8, 8, 8, 8, 8, 8]);
                let eid = parse_i64_field(&fields, 0, None, file_label, line_no, "EID")?;
                let pid = parse_i64_field(&fields, 1, None, file_label, line_no, "PID")?;
                let n1 = parse_i64_field(&fields, 2, None, file_label, line_no, "N1")?;
                let n2 = parse_i64_field(&fields, 3, None, file_label, line_no, "N2")?;
                let n3 = parse_i64_field(&fields, 4, None, file_label, line_no, "N3")?;
                let n4_opt = parse_i64_field(&fields, 5, Some(0), file_label, line_no, "N4")?;
                let is_tri = n4_opt == 0 || n4_opt == n3;
                let n4 = if is_tri { n3 } else { n4_opt };
                acc.shells.push(LsShellElement {
                    eid,
                    pid,
                    nodes: [n1, n2, n3, n4],
                    is_tri,
                });
            }
            ActiveKeyword::ElementBeam => {
                let fields = split_card_fields(line_trimmed, &[8, 8, 8, 8, 8]);
                let eid = parse_i64_field(&fields, 0, None, file_label, line_no, "EID")?;
                let pid = parse_i64_field(&fields, 1, None, file_label, line_no, "PID")?;
                let n1 = parse_i64_field(&fields, 2, None, file_label, line_no, "N1")?;
                let n2 = parse_i64_field(&fields, 3, None, file_label, line_no, "N2")?;
                let n3_raw = parse_i64_field(&fields, 4, Some(0), file_label, line_no, "N3")?;
                acc.beams.push(LsBeamElement {
                    eid,
                    pid,
                    n1,
                    n2,
                    n3: if n3_raw > 0 { Some(n3_raw) } else { None },
                });
            }
            ActiveKeyword::ElementSolid => {
                let fields = split_card_fields(line_trimmed, &[8; 10]);
                // Support 1-line 10-field solid OR 2-line (EID, PID) + (N1..N8)
                if card_buf.is_empty() && fields.len() >= 10 {
                    let eid = parse_i64_field(&fields, 0, None, file_label, line_no, "EID")?;
                    let pid = parse_i64_field(&fields, 1, None, file_label, line_no, "PID")?;
                    let mut nodes = [0i64; 8];
                    for (k, node) in nodes.iter_mut().enumerate() {
                        *node = parse_i64_field(&fields, 2 + k, None, file_label, line_no, "N")?;
                    }
                    acc.solids.push(LsSolidElement { eid, pid, nodes });
                } else {
                    card_buf.push((line_no, line_trimmed.to_string()));
                    if card_buf.len() == 2 {
                        let (l1, ref s1) = card_buf[0];
                        let (l2, ref s2) = card_buf[1];
                        let f1 = split_card_fields(s1, &[8, 8]);
                        let f2 = split_card_fields(s2, &[8; 8]);
                        let eid = parse_i64_field(&f1, 0, None, file_label, l1, "EID")?;
                        let pid = parse_i64_field(&f1, 1, None, file_label, l1, "PID")?;
                        let mut nodes = [0i64; 8];
                        for (k, node) in nodes.iter_mut().enumerate() {
                            *node = parse_i64_field(&f2, k, None, file_label, l2, "N")?;
                        }
                        acc.solids.push(LsSolidElement { eid, pid, nodes });
                        card_buf.clear();
                    }
                }
            }
            ActiveKeyword::Part => {
                card_buf.push((line_no, line_trimmed.to_string()));
                if card_buf.len() == 2 {
                    let title = card_buf[0].1.trim().to_string();
                    let (l2, ref s2) = card_buf[1];
                    let f = split_card_fields(s2, &[10; 8]);
                    let pid = parse_i64_field(&f, 0, None, file_label, l2, "PID")?;
                    let secid = parse_i64_field(&f, 1, None, file_label, l2, "SECID")?;
                    let mid = parse_i64_field(&f, 2, None, file_label, l2, "MID")?;
                    acc.parts.push(LsPart {
                        pid,
                        title,
                        secid,
                        mid,
                    });
                    card_buf.clear();
                }
            }
            ActiveKeyword::SectionShell => {
                card_buf.push((line_no, line_trimmed.to_string()));
                if card_buf.len() == 2 {
                    let (l1, ref s1) = card_buf[0];
                    let (l2, ref s2) = card_buf[1];
                    let f1 = split_card_fields(s1, &[10; 8]);
                    let f2 = split_card_fields(s2, &[10; 8]);
                    let secid = parse_i64_field(&f1, 0, None, file_label, l1, "SECID")?;
                    let elform = parse_i64_field(&f1, 1, Some(2), file_label, l1, "ELFORM")? as i32;
                    let shrf = parse_f64_field(&f1, 2, Some(5.0 / 6.0), file_label, l1, "SHRF")?;
                    let nip = parse_i64_field(&f1, 3, Some(2), file_label, l1, "NIP")?
                        .max(1) as usize;
                    let t1 = parse_f64_field(&f2, 0, None, file_label, l2, "T1")?;
                    let t2 = parse_f64_field(&f2, 1, Some(t1), file_label, l2, "T2")?;
                    let t3 = parse_f64_field(&f2, 2, Some(t1), file_label, l2, "T3")?;
                    let t4 = parse_f64_field(&f2, 3, Some(t1), file_label, l2, "T4")?;
                    let nloc = parse_f64_field(&f2, 4, Some(0.0), file_label, l2, "NLOC")?;
                    acc.sections_shell.push(LsSectionShell {
                        secid,
                        elform,
                        shrf,
                        nip,
                        thicknesses: [
                            t1,
                            if t2 > 0.0 { t2 } else { t1 },
                            if t3 > 0.0 { t3 } else { t1 },
                            if t4 > 0.0 { t4 } else { t1 },
                        ],
                        nloc,
                    });
                    card_buf.clear();
                }
            }
            ActiveKeyword::MatElastic => {
                let f = split_card_fields(line_trimmed, &[10; 8]);
                let mid = parse_i64_field(&f, 0, None, file_label, line_no, "MID")?;
                let ro = parse_f64_field(&f, 1, None, file_label, line_no, "RO")?;
                let e = parse_f64_field(&f, 2, None, file_label, line_no, "E")?;
                let pr = parse_f64_field(&f, 3, Some(0.3), file_label, line_no, "PR")?;
                acc.materials.push(LsMaterial::Elastic { mid, ro, e, pr });
            }
            ActiveKeyword::Mat024 => {
                card_buf.push((line_no, line_trimmed.to_string()));
                if card_buf.len() == 4 {
                    flush_mat024(&card_buf, file_label, acc)?;
                    card_buf.clear();
                }
            }
            ActiveKeyword::DefineCurve => {
                if current_curve.is_none() {
                    let f = split_card_fields(line_trimmed, &[10; 8]);
                    let lcid = parse_i64_field(&f, 0, None, file_label, line_no, "LCID")?;
                    let sfa = parse_f64_field(&f, 2, Some(1.0), file_label, line_no, "SFA")?;
                    let sfo = parse_f64_field(&f, 3, Some(1.0), file_label, line_no, "SFO")?;
                    let offa = parse_f64_field(&f, 4, Some(0.0), file_label, line_no, "OFFA")?;
                    let offo = parse_f64_field(&f, 5, Some(0.0), file_label, line_no, "OFFO")?;
                    current_curve = Some(LsCurve {
                        lcid,
                        sfa: if sfa == 0.0 { 1.0 } else { sfa },
                        sfo: if sfo == 0.0 { 1.0 } else { sfo },
                        offa,
                        offo,
                        points: Vec::new(),
                    });
                } else if let Some(c) = &mut current_curve {
                    let f = split_card_fields(line_trimmed, &[20, 20]);
                    let a1 = parse_f64_field(&f, 0, None, file_label, line_no, "A1")?;
                    let o1 = parse_f64_field(&f, 1, None, file_label, line_no, "O1")?;
                    c.points.push([a1 * c.sfa + c.offa, o1 * c.sfo + c.offo]);
                }
            }
            ActiveKeyword::ConstrainedSpotweld { with_id } => {
                if with_id {
                    card_buf.push((line_no, line_trimmed.to_string()));
                    if card_buf.len() == 2 {
                        let (l1, ref s1) = card_buf[0];
                        let (l2, ref s2) = card_buf[1];
                        let f1 = split_card_fields(s1, &[10, 70]);
                        let id = parse_i64_field(&f1, 0, Some(0), file_label, l1, "ID")?;
                        let sw = parse_spotweld_card(s2, Some(id), file_label, l2)?;
                        acc.spotwelds.push(sw);
                        card_buf.clear();
                    }
                } else {
                    let sw = parse_spotweld_card(line_trimmed, None, file_label, line_no)?;
                    acc.spotwelds.push(sw);
                }
            }
            ActiveKeyword::ElementMass => {
                let f = split_card_fields(line_trimmed, &[8, 8, 16]);
                let eid = parse_i64_field(&f, 0, None, file_label, line_no, "EID")?;
                let nid = parse_i64_field(&f, 1, None, file_label, line_no, "NID")?;
                let mass = parse_f64_field(&f, 2, None, file_label, line_no, "MASS")?;
                acc.mass_elements.push(LsMassElement { eid, nid, mass });
            }
            ActiveKeyword::InitialVelocity { generation } => {
                if generation {
                    card_buf.push((line_no, line_trimmed.to_string()));
                    if card_buf.len() == 2 {
                        let (l1, ref s1) = card_buf[0];
                        let f1 = split_card_fields(s1, &[10; 8]);
                        let nsid = parse_i64_field(&f1, 0, Some(0), file_label, l1, "ID")?;
                        let vx = parse_f64_field(&f1, 3, Some(0.0), file_label, l1, "VX")?;
                        let vy = parse_f64_field(&f1, 4, Some(0.0), file_label, l1, "VY")?;
                        let vz = parse_f64_field(&f1, 5, Some(0.0), file_label, l1, "VZ")?;
                        let vxr = parse_f64_field(&f1, 6, Some(0.0), file_label, l1, "VXR")?;
                        let vyr = parse_f64_field(&f1, 7, Some(0.0), file_label, l1, "VYR")?;
                        acc.initial_velocities.push(LsInitialVelocity {
                            nsid,
                            v: [vx, vy, vz],
                            vr: [vxr, vyr, 0.0],
                        });
                        card_buf.clear();
                    }
                } else {
                    let f = split_card_fields(line_trimmed, &[10; 8]);
                    let nsid = parse_i64_field(&f, 0, Some(0), file_label, line_no, "NSID")?;
                    let vx = parse_f64_field(&f, 1, Some(0.0), file_label, line_no, "VX")?;
                    let vy = parse_f64_field(&f, 2, Some(0.0), file_label, line_no, "VY")?;
                    let vz = parse_f64_field(&f, 3, Some(0.0), file_label, line_no, "VZ")?;
                    let vxr = parse_f64_field(&f, 4, Some(0.0), file_label, line_no, "VXR")?;
                    let vyr = parse_f64_field(&f, 5, Some(0.0), file_label, line_no, "VYR")?;
                    let vzr = parse_f64_field(&f, 6, Some(0.0), file_label, line_no, "VZR")?;
                    acc.initial_velocities.push(LsInitialVelocity {
                        nsid,
                        v: [vx, vy, vz],
                        vr: [vxr, vyr, vzr],
                    });
                }
            }
        }
    }

    flush_pending_card(mode, &mut card_buf, file_label, acc)?;
    flush_curve(&mut current_curve, acc);
    Ok(())
}

fn parse_spotweld_card(
    line: &str,
    id: Option<i64>,
    file: &str,
    line_no: usize,
) -> Result<LsSpotWeld, LsDynaError> {
    let f = split_card_fields(line, &[10; 8]);
    let n1 = parse_i64_field(&f, 0, None, file, line_no, "N1")?;
    let n2 = parse_i64_field(&f, 1, None, file, line_no, "N2")?;
    let sn = parse_f64_field(&f, 2, Some(1.0e20), file, line_no, "SN")?;
    let ss = parse_f64_field(&f, 3, Some(1.0e20), file, line_no, "SS")?;
    let n_exp = parse_f64_field(&f, 4, Some(2.0), file, line_no, "N")?;
    let m_exp = parse_f64_field(&f, 5, Some(2.0), file, line_no, "M")?;
    let tf = parse_f64_field(&f, 6, Some(1.0e20), file, line_no, "TF")?;
    let ep = parse_f64_field(&f, 7, Some(1.0e20), file, line_no, "EP")?;
    Ok(LsSpotWeld {
        id,
        n1,
        n2,
        sn,
        ss,
        n_exp,
        m_exp,
        tf,
        ep,
    })
}

fn flush_pending_card(
    mode: ActiveKeyword,
    card_buf: &mut Vec<(usize, String)>,
    file_label: &str,
    acc: &mut ParseAccumulator,
) -> Result<(), LsDynaError> {
    if card_buf.is_empty() {
        return Ok(());
    }
    match mode {
        ActiveKeyword::Mat024 if card_buf.len() >= 2 => {
            flush_mat024(card_buf, file_label, acc)?;
            card_buf.clear();
        }
        ActiveKeyword::InitialVelocity { generation: true } if card_buf.len() == 1 => {
            let (l1, ref s1) = card_buf[0];
            let f1 = split_card_fields(s1, &[10; 8]);
            let nsid = parse_i64_field(&f1, 0, Some(0), file_label, l1, "ID")?;
            let vx = parse_f64_field(&f1, 3, Some(0.0), file_label, l1, "VX")?;
            let vy = parse_f64_field(&f1, 4, Some(0.0), file_label, l1, "VY")?;
            let vz = parse_f64_field(&f1, 5, Some(0.0), file_label, l1, "VZ")?;
            acc.initial_velocities.push(LsInitialVelocity {
                nsid,
                v: [vx, vy, vz],
                vr: [0.0, 0.0, 0.0],
            });
            card_buf.clear();
        }
        _ => {
            card_buf.clear();
        }
    }
    Ok(())
}

fn flush_mat024(
    cards: &[(usize, String)],
    file_label: &str,
    acc: &mut ParseAccumulator,
) -> Result<(), LsDynaError> {
    let (l1, ref s1) = cards[0];
    let (l2, ref s2) = cards[1];
    let f1 = split_card_fields(s1, &[10; 8]);
    let f2 = split_card_fields(s2, &[10; 8]);

    let mid = parse_i64_field(&f1, 0, None, file_label, l1, "MID")?;
    let ro = parse_f64_field(&f1, 1, None, file_label, l1, "RO")?;
    let e = parse_f64_field(&f1, 2, None, file_label, l1, "E")?;
    let pr = parse_f64_field(&f1, 3, Some(0.3), file_label, l1, "PR")?;
    let sigy = parse_f64_field(&f1, 4, Some(0.0), file_label, l1, "SIGY")?;
    let etan = parse_f64_field(&f1, 5, Some(0.0), file_label, l1, "ETAN")?;
    let fail = parse_f64_field(&f1, 6, Some(1.0e20), file_label, l1, "FAIL")?;

    let c = parse_f64_field(&f2, 0, Some(0.0), file_label, l2, "C")?;
    let p = parse_f64_field(&f2, 1, Some(0.0), file_label, l2, "P")?;
    let lcss = parse_i64_field(&f2, 2, Some(0), file_label, l2, "LCSS")?;

    let mut inline_curve = Vec::new();
    if cards.len() >= 4 {
        let (l3, ref s3) = cards[2];
        let (l4, ref s4) = cards[3];
        let f3 = split_card_fields(s3, &[10; 8]);
        let f4 = split_card_fields(s4, &[10; 8]);
        for k in 0..8 {
            let eps = parse_f64_field(&f3, k, Some(0.0), file_label, l3, "EPS")?;
            let sig = parse_f64_field(&f4, k, Some(0.0), file_label, l4, "ES")?;
            if sig > 0.0 {
                inline_curve.push([eps, sig]);
            }
        }
    }

    acc.materials.push(LsMaterial::PiecewiseLinearPlasticity {
        mid,
        ro,
        e,
        pr,
        sigy,
        etan,
        fail,
        c,
        p,
        lcss,
        inline_curve,
    });
    Ok(())
}

impl LsDynaDeck {
    /// Normalizes all geometry, material properties, loads, spot-welds, and initial velocities
    /// to SI units (`m, s, kg, N, Pa`) and crash-sim axes (`+X` forward, `+Y` up, `+Z` right),
    /// computes mesh quality metrics, resolves part/weld properties, and validates references.
    pub fn normalize_to_si(
        &self,
        units: UnitSystem,
        axes: AxisConvention,
    ) -> Result<NormalizedVehicleDeck, LsDynaError> {
        let scale = units.scale_factors();

        let nodes: Vec<LsNode> = self
            .nodes
            .iter()
            .map(|n| {
                let p = axes.map_vec3([
                    n.pos[0] * scale.length_to_m,
                    n.pos[1] * scale.length_to_m,
                    n.pos[2] * scale.length_to_m,
                ]);
                LsNode {
                    nid: n.nid,
                    pos: p,
                    tc: n.tc,
                    rc: n.rc,
                }
            })
            .collect();

        let mut node_map: HashMap<i64, usize> = HashMap::with_capacity(nodes.len());
        for (idx, n) in nodes.iter().enumerate() {
            node_map.insert(n.nid, idx);
        }

        let curves: Vec<LsCurve> = self.curves.clone();
        let curve_map: HashMap<i64, &LsCurve> = curves.iter().map(|c| (c.lcid, c)).collect();

        let materials: Vec<LsMaterial> = self
            .materials
            .iter()
            .map(|m| match m {
                LsMaterial::Elastic { mid, ro, e, pr } => LsMaterial::Elastic {
                    mid: *mid,
                    ro: ro * scale.density_to_kg_m3,
                    e: e * scale.stress_to_pa,
                    pr: *pr,
                },
                LsMaterial::PiecewiseLinearPlasticity {
                    mid,
                    ro,
                    e,
                    pr,
                    sigy,
                    etan,
                    fail,
                    c,
                    p,
                    lcss,
                    inline_curve,
                } => LsMaterial::PiecewiseLinearPlasticity {
                    mid: *mid,
                    ro: ro * scale.density_to_kg_m3,
                    e: e * scale.stress_to_pa,
                    pr: *pr,
                    sigy: sigy * scale.stress_to_pa,
                    etan: etan * scale.stress_to_pa,
                    fail: *fail,
                    c: c * scale.rate_to_inv_s,
                    p: *p,
                    lcss: *lcss,
                    inline_curve: inline_curve
                        .iter()
                        .map(|&[ep, sig]| [ep, sig * scale.stress_to_pa])
                        .collect(),
                },
            })
            .collect();

        let sections_shell: Vec<LsSectionShell> = self
            .sections_shell
            .iter()
            .map(|s| LsSectionShell {
                secid: s.secid,
                elform: s.elform,
                shrf: s.shrf,
                nip: s.nip,
                thicknesses: [
                    s.thicknesses[0] * scale.length_to_m,
                    s.thicknesses[1] * scale.length_to_m,
                    s.thicknesses[2] * scale.length_to_m,
                    s.thicknesses[3] * scale.length_to_m,
                ],
                nloc: s.nloc,
            })
            .collect();

        let spotwelds: Vec<LsSpotWeld> = self
            .spotwelds
            .iter()
            .map(|sw| LsSpotWeld {
                id: sw.id,
                n1: sw.n1,
                n2: sw.n2,
                sn: sw.sn * scale.force_to_n,
                ss: sw.ss * scale.force_to_n,
                n_exp: sw.n_exp,
                m_exp: sw.m_exp,
                tf: sw.tf * scale.time_to_s,
                ep: sw.ep,
            })
            .collect();

        let mass_elements: Vec<LsMassElement> = self
            .mass_elements
            .iter()
            .map(|me| LsMassElement {
                eid: me.eid,
                nid: me.nid,
                mass: me.mass * scale.mass_to_kg,
            })
            .collect();

        let initial_velocities: Vec<LsInitialVelocity> = self
            .initial_velocities
            .iter()
            .map(|iv| LsInitialVelocity {
                nsid: iv.nsid,
                v: axes.map_vec3([
                    iv.v[0] * scale.velocity_to_mps,
                    iv.v[1] * scale.velocity_to_mps,
                    iv.v[2] * scale.velocity_to_mps,
                ]),
                vr: axes.map_vec3([
                    iv.vr[0] / scale.time_to_s,
                    iv.vr[1] / scale.time_to_s,
                    iv.vr[2] / scale.time_to_s,
                ]),
            })
            .collect();

        // Validate references across shells, beams, solids, parts, mass, spotwelds
        let part_map: HashMap<i64, &LsPart> = self.parts.iter().map(|p| (p.pid, p)).collect();
        let sec_map: HashMap<i64, &LsSectionShell> =
            sections_shell.iter().map(|s| (s.secid, s)).collect();
        let mat_map: HashMap<i64, &LsMaterial> = materials.iter().map(|m| (m.mid(), m)).collect();

        for p in &self.parts {
            if !sec_map.contains_key(&p.secid) {
                return Err(LsDynaError::MissingReference {
                    kind: "SECTION_SHELL",
                    id: p.secid,
                });
            }
            if !mat_map.contains_key(&p.mid) {
                return Err(LsDynaError::MissingReference {
                    kind: "MAT",
                    id: p.mid,
                });
            }
        }
        for sh in &self.shells {
            if !part_map.contains_key(&sh.pid) {
                return Err(LsDynaError::MissingReference {
                    kind: "PART",
                    id: sh.pid,
                });
            }
            let n_cnt = if sh.is_tri { 3 } else { 4 };
            for &nid in &sh.nodes[..n_cnt] {
                if !node_map.contains_key(&nid) {
                    return Err(LsDynaError::MissingReference { kind: "NODE", id: nid });
                }
            }
        }
        for bm in &self.beams {
            if !node_map.contains_key(&bm.n1) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: bm.n1 });
            }
            if !node_map.contains_key(&bm.n2) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: bm.n2 });
            }
        }
        for so in &self.solids {
            for &nid in &so.nodes {
                if !node_map.contains_key(&nid) {
                    return Err(LsDynaError::MissingReference { kind: "NODE", id: nid });
                }
            }
        }
        for me in &mass_elements {
            if !node_map.contains_key(&me.nid) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: me.nid });
            }
        }
        for sw in &spotwelds {
            if !node_map.contains_key(&sw.n1) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: sw.n1 });
            }
            if !node_map.contains_key(&sw.n2) {
                return Err(LsDynaError::MissingReference { kind: "NODE", id: sw.n2 });
            }
        }

        let mut warnings = Vec::new();
        for m in &materials {
            if let LsMaterial::PiecewiseLinearPlasticity { lcss, .. } = m
                && *lcss > 0 && !curve_map.contains_key(lcss) {
                    return Err(LsDynaError::MissingReference {
                        kind: "DEFINE_CURVE",
                        id: *lcss,
                    });
                }
        }

        // Convert curve stress ordinates when referenced by MAT_024
        let mut normalized_curves = curves;
        let stress_lcss: BTreeSet<i64> = materials
            .iter()
            .filter_map(|m| match m {
                LsMaterial::PiecewiseLinearPlasticity { lcss, .. } if *lcss > 0 => Some(*lcss),
                _ => None,
            })
            .collect();
        for c in &mut normalized_curves {
            if stress_lcss.contains(&c.lcid) {
                for pt in &mut c.points {
                    pt[1] *= scale.stress_to_pa;
                }
            }
        }

        build_normalized_deck(
            self.title.clone(),
            nodes,
            self.shells.clone(),
            self.beams.clone(),
            self.solids.clone(),
            self.parts.clone(),
            sections_shell,
            materials,
            normalized_curves,
            spotwelds,
            mass_elements,
            initial_velocities,
            self.source_files.clone(),
            self.sha256_hex.clone(),
            units,
            axes,
            FidelityLevel::Full,
            &mut warnings,
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LsDynaDeck {
    pub title: String,
    pub nodes: Vec<LsNode>,
    pub shells: Vec<LsShellElement>,
    pub beams: Vec<LsBeamElement>,
    pub solids: Vec<LsSolidElement>,
    pub parts: Vec<LsPart>,
    pub sections_shell: Vec<LsSectionShell>,
    pub materials: Vec<LsMaterial>,
    pub curves: Vec<LsCurve>,
    pub spotwelds: Vec<LsSpotWeld>,
    pub mass_elements: Vec<LsMassElement>,
    pub initial_velocities: Vec<LsInitialVelocity>,
    pub source_files: Vec<String>,
    pub sha256_hex: String,
}