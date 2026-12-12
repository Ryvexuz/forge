#![allow(dead_code)]

#[allow(dead_code)]
pub mod reference;
#[allow(dead_code)]
pub mod stability;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use rigid_body::settings::{
    Rigid31Settings, open_safe_under_root, parse_strict_f64, read_bounded_no_symlink,
    validate_relative_path,
};
use rigid_body::{PhysicsError, Quat, Vec3};

pub const REQUIRED_FIXTURES: [&str; 8] = [
    "broadphase.cases",
    "convex.ref",
    "driven.inputs",
    "driven.scene",
    "dynamics.ref",
    "invalid.cases",
    "rest.trace",
    "stack1000.scene",
];

#[derive(Debug, Clone)]
pub struct SectionedFixture {
    pub schema: u64,
    pub declared_cases: usize,
    pub provenance_id: String,
    pub units: String,
    pub header: BTreeMap<String, String>,
    pub sections: Vec<(String, BTreeMap<String, String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceEntry {
    pub file: String,
    pub provenance_id: String,
    pub schema: u64,
    pub cases: usize,
    pub bytes: usize,
    pub sha256: String,
}

pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn load_crate_settings() -> (PathBuf, Rigid31Settings) {
    let dir = crate_dir();
    let settings =
        Rigid31Settings::load_from_crate_dir(&dir).expect("failed to load crate broadsword.toml");
    (dir, settings)
}

#[allow(unused_imports)]
pub use foundation::sha256::sha256_hex;

fn unquote_if_quoted(val: &str, line_num: usize) -> Result<String, PhysicsError> {
    if val.starts_with('"') {
        if !val.ends_with('"') || val.len() < 2 {
            return Err(PhysicsError::MalformedSyntax {
                line: line_num,
                detail: "unterminated quoted string".to_string(),
            });
        }
        let inner = &val[1..val.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                let esc = chars.next().ok_or_else(|| PhysicsError::MalformedSyntax {
                    line: line_num,
                    detail: "trailing escape in string".to_string(),
                })?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex: String = chars.by_ref().take(4).collect();
                        let code = u32::from_str_radix(&hex, 16).map_err(|_| {
                            PhysicsError::MalformedSyntax {
                                line: line_num,
                                detail: format!("invalid unicode escape \\u{hex}"),
                            }
                        })?;
                        let uc = char::from_u32(code).ok_or_else(|| PhysicsError::MalformedSyntax {
                            line: line_num,
                            detail: format!("invalid unicode scalar U+{code:04X}"),
                        })?;
                        out.push(uc);
                    }
                    other => {
                        return Err(PhysicsError::MalformedSyntax {
                            line: line_num,
                            detail: format!("unsupported escape '\\{other}'"),
                        });
                    }
                }
            } else {
                out.push(ch);
            }
        }
        Ok(out)
    } else {
        Ok(val.to_string())
    }
}

pub fn parse_sectioned_fixture(
    text: &str,
    max_declared_cases: usize,
) -> Result<SectionedFixture, PhysicsError> {
    if text.trim().is_empty() {
        return Err(PhysicsError::EmptyInput);
    }

    for (line_idx, ch) in text.chars().enumerate() {
        if matches!(
            ch,
            '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
        ) {
            return Err(PhysicsError::MalformedSyntax {
                line: line_idx + 1,
                detail: format!("forbidden non-LF character U+{:04X}", ch as u32),
            });
        }
    }

    let mut header = BTreeMap::new();
    let mut sections: Vec<(String, BTreeMap<String, String>)> = Vec::new();
    let mut section_names = BTreeSet::new();
    let mut current_section: Option<(String, BTreeMap<String, String>)> = None;

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            if !trimmed.ends_with(']') {
                return Err(PhysicsError::MalformedSyntax {
                    line: line_num,
                    detail: "unclosed section header".to_string(),
                });
            }
            if let Some(prev) = current_section.take() {
                sections.push(prev);
            }
            let name = trimmed[1..trimmed.len() - 1].trim().to_string();
            if name.is_empty() || !section_names.insert(name.clone()) {
                return Err(PhysicsError::DuplicateKey {
                    key: format!("section:{name}"),
                });
            }
            current_section = Some((name, BTreeMap::new()));
            continue;
        }

        let Some((raw_k, raw_v)) = trimmed.split_once('=') else {
            return Err(PhysicsError::MalformedSyntax {
                line: line_num,
                detail: "expected 'key = value'".to_string(),
            });
        };
        let key = raw_k.trim_matches([' ', '\t']).to_string();
        if key.is_empty() {
            return Err(PhysicsError::MalformedSyntax {
                line: line_num,
                detail: "empty key".to_string(),
            });
        }
        let val = unquote_if_quoted(raw_v.trim_matches([' ', '\t']), line_num)?;

        let target_map = match current_section.as_mut() {
            Some((_, m)) => m,
            None => &mut header,
        };
        if target_map.contains_key(&key) {
            return Err(PhysicsError::DuplicateKey { key });
        }
        target_map.insert(key, val);
    }

    if let Some(last) = current_section.take() {
        sections.push(last);
    }

    let schema_str = header
        .get("schema")
        .ok_or_else(|| PhysicsError::MissingSetting {
            key: "schema".to_string(),
        })?;
    let schema = schema_str
        .parse::<u64>()
        .map_err(|_| PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("invalid schema '{schema_str}'"),
        })?;
    if schema != 1 {
        return Err(PhysicsError::UnknownVersion(schema));
    }

    let declared_str = header
        .get("declared_cases")
        .ok_or_else(|| PhysicsError::MissingSetting {
            key: "declared_cases".to_string(),
        })?;
    let declared_cases =
        declared_str
            .parse::<usize>()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid declared_cases '{declared_str}'"),
            })?;
    if declared_cases == 0 {
        return Err(PhysicsError::OutOfBand {
            field: "declared_cases".to_string(),
            detail: "declared_cases must be > 0".to_string(),
        });
    }
    if declared_cases > max_declared_cases {
        return Err(PhysicsError::ResourceLimit {
            context: format!("declared_cases {declared_cases} exceeds cap {max_declared_cases}"),
        });
    }

    let provenance_id = header
        .get("provenance_id")
        .ok_or_else(|| PhysicsError::MissingSetting {
            key: "provenance_id".to_string(),
        })?
        .clone();
    if provenance_id.is_empty() {
        return Err(PhysicsError::MissingSetting {
            key: "provenance_id".to_string(),
        });
    }

    let units = header
        .get("units")
        .ok_or_else(|| PhysicsError::MissingSetting {
            key: "units".to_string(),
        })?
        .clone();
    if units.is_empty() {
        return Err(PhysicsError::MissingSetting {
            key: "units".to_string(),
        });
    }

    Ok(SectionedFixture {
        schema,
        declared_cases,
        provenance_id,
        units,
        header,
        sections,
    })
}

pub fn count_actual_cases(file_name: &str, fixture: &SectionedFixture) -> usize {
    match file_name {
        "stack1000.scene" => fixture
            .sections
            .iter()
            .filter(|(n, _)| n.starts_with("case:"))
            .count(),
        "rest.trace" => fixture
            .sections
            .iter()
            .filter(|(n, _)| n.starts_with("checkpoint:"))
            .count(),
        "driven.scene" => {
            let has_free = fixture.sections.iter().any(|(n, _)| n == "body:free_box") as usize;
            let joints = fixture
                .sections
                .iter()
                .filter(|(n, _)| n.starts_with("joint:"))
                .count();
            has_free + joints
        }
        "driven.inputs" => fixture
            .sections
            .iter()
            .filter(|(n, _)| n.starts_with("impulse:"))
            .count(),
        _ => fixture
            .sections
            .iter()
            .filter(|(n, _)| n.starts_with("case:"))
            .count(),
    }
}

pub fn parse_vec3_csv(raw: &str, field: &str) -> Result<Vec3, PhysicsError> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 3 {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("expected 3 comma-separated floats for '{field}', got '{raw}'"),
        });
    }
    let x = parse_strict_f64(parts[0].trim(), field)?;
    let y = parse_strict_f64(parts[1].trim(), field)?;
    let z = parse_strict_f64(parts[2].trim(), field)?;
    Ok(Vec3::new(x, y, z))
}

pub fn parse_quat_csv(raw: &str, field: &str) -> Result<Quat, PhysicsError> {
    let parts: Vec<&str> = raw.split(',').collect();
    if parts.len() != 4 {
        return Err(PhysicsError::MalformedSyntax {
            line: 0,
            detail: format!("expected 4 comma-separated floats for '{field}', got '{raw}'"),
        });
    }
    let w = parse_strict_f64(parts[0].trim(), field)?;
    let x = parse_strict_f64(parts[1].trim(), field)?;
    let y = parse_strict_f64(parts[2].trim(), field)?;
    let z = parse_strict_f64(parts[3].trim(), field)?;
    Quat::new(w, x, y, z).try_normalized(field)
}

pub fn parse_provenance_table(crate_root: &Path) -> Result<Vec<ProvenanceEntry>, PhysicsError> {
    let prov_path = crate_root.join("reference").join("PROVENANCE.md");
    let text = read_bounded_no_symlink(&prov_path, 65_536)?;
    let mut entries = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            continue;
        }
        let cols: Vec<&str> = trimmed
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if cols.len() != 6 || cols[0] == "File" || cols[0].starts_with("---") {
            continue;
        }
        let strip_bt = |s: &str| s.trim_matches('`').to_string();
        let file = strip_bt(cols[0]);
        let provenance_id = strip_bt(cols[1]);
        let schema = strip_bt(cols[2])
            .parse::<u64>()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid provenance schema for '{file}'"),
            })?;
        let cases = strip_bt(cols[3])
            .parse::<usize>()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid provenance cases for '{file}'"),
            })?;
        let bytes = strip_bt(cols[4])
            .parse::<usize>()
            .map_err(|_| PhysicsError::MalformedSyntax {
                line: 0,
                detail: format!("invalid provenance bytes for '{file}'"),
            })?;
        let sha256 = strip_bt(cols[5]);
        entries.push(ProvenanceEntry {
            file,
            provenance_id,
            schema,
            cases,
            bytes,
            sha256,
        });
    }
    Ok(entries)
}

pub fn load_verified_fixture_bytes(
    crate_root: &Path,
    settings: &Rigid31Settings,
    file_name: &str,
) -> Result<Vec<u8>, PhysicsError> {
    let rel_dir = validate_relative_path(&settings.rigid31_fixture_dir)?;
    let fixture_root = crate_root.join(rel_dir);
    open_safe_under_root(&fixture_root, file_name, settings.rigid31_max_input_bytes)
}
