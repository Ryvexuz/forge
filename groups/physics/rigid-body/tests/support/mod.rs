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

pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let base = i * 4;
            *word = u32::from_be_bytes([
                chunk[base],
                chunk[base + 1],
                chunk[base + 2],
                chunk[base + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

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
