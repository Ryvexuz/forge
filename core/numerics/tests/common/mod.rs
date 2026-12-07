#![allow(dead_code)]

use numerics::dense::{DMatrix, DVector};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const EXPECTED_AREAS: [&str; 7] = [
    "dense", "decomp", "sparse", "fft", "ode", "ad", "optim",
];

#[derive(Debug, Clone)]
pub struct RefCase {
    pub id: String,
    pub fields: BTreeMap<String, String>,
}

impl RefCase {
    pub fn get_str(&self, key: &str) -> Result<&str, String> {
        self.fields
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("case `{}` missing field `{key}`", self.id))
    }

    pub fn get_usize(&self, key: &str) -> Result<usize, String> {
        let s = self.get_str(key)?;
        s.parse::<usize>()
            .map_err(|e| format!("case `{}` field `{key}` invalid usize `{s}`: {e}", self.id))
    }

    pub fn get_f64(&self, key: &str) -> Result<f64, String> {
        let s = self.get_str(key)?;
        s.parse::<f64>()
            .map_err(|e| format!("case `{}` field `{key}` invalid f64 `{s}`: {e}", self.id))
    }

    pub fn get_vec(&self, key: &str) -> Result<DVector, String> {
        let s = self.get_str(key)?;
        let vals = parse_f64_list(s)
            .map_err(|e| format!("case `{}` field `{key}`: {e}", self.id))?;
        Ok(DVector::from_vec(vals))
    }

    pub fn get_matrix(&self, key: &str, rows: usize, cols: usize) -> Result<DMatrix, String> {
        let s = self.get_str(key)?;
        let vals = parse_f64_list(s)
            .map_err(|e| format!("case `{}` field `{key}`: {e}", self.id))?;
        DMatrix::from_row_major(rows, cols, vals)
            .map_err(|e| format!("case `{}` field `{key}` matrix shape: {e}", self.id))
    }

    pub fn get_triplets(&self, key: &str) -> Result<Vec<(usize, usize, f64)>, String> {
        let s = self.get_str(key)?;
        let mut out = Vec::new();
        for tok in s.split_whitespace() {
            let parts: Vec<&str> = tok.split(':').collect();
            if parts.len() != 3 {
                return Err(format!("invalid triplet `{tok}` in case `{}`", self.id));
            }
            let r = parts[0]
                .parse::<usize>()
                .map_err(|e| format!("triplet row `{}`: {e}", parts[0]))?;
            let c = parts[1]
                .parse::<usize>()
                .map_err(|e| format!("triplet col `{}`: {e}", parts[1]))?;
            let v = parts[2]
                .parse::<f64>()
                .map_err(|e| format!("triplet val `{}`: {e}", parts[2]))?;
            out.push((r, c, v));
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct RefFile {
    pub headers: BTreeMap<String, String>,
    pub cases: Vec<RefCase>,
}

pub fn ref_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("ref")
}

pub fn parse_f64_list(s: &str) -> Result<Vec<f64>, String> {
    let mut out = Vec::new();
    for tok in s.split_whitespace() {
        let v = tok
            .parse::<f64>()
            .map_err(|e| format!("invalid float `{tok}`: {e}"))?;
        out.push(v);
    }
    Ok(out)
}

pub fn load_ref_file(area: &str) -> Result<RefFile, String> {
    let path = ref_dir().join(format!("{area}.ref"));
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_ref_str(&raw, area)
}

pub fn parse_ref_str(raw: &str, expected_area: &str) -> Result<RefFile, String> {
    if raw.contains('\r') {
        return Err("ref fixture must use LF line endings (found CR)".to_string());
    }

    let mut headers = BTreeMap::new();
    let mut cases: Vec<RefCase> = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut current: Option<RefCase> = None;

    for (line_idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with("[case ") && trimmed.ends_with(']') {
            if let Some(prev) = current.take() {
                cases.push(prev);
            }
            let id = trimmed[6..trimmed.len() - 1].trim().to_string();
            if id.is_empty() {
                return Err(format!("empty case id on line {}", line_idx + 1));
            }
            if !seen_ids.insert(id.clone()) {
                return Err(format!("duplicate case id `{id}`"));
            }
            current = Some(RefCase {
                id,
                fields: BTreeMap::new(),
            });
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(format!(
                "malformed key=value on line {}: `{trimmed}`",
                line_idx + 1
            ));
        };
        let key = k.trim().to_string();
        let val = v.trim().to_string();
        if let Some(ref mut cur) = current {
            cur.fields.insert(key, val);
        } else {
            headers.insert(key, val);
        }
    }
    if let Some(prev) = current.take() {
        cases.push(prev);
    }

    for req in [
        "format",
        "area",
        "generator",
        "python",
        "numpy",
        "mpmath",
        "cases",
    ] {
        let val = headers
            .get(req)
            .ok_or_else(|| format!("missing required provenance header `{req}`"))?;
        if val.is_empty() {
            return Err(format!("empty provenance header `{req}`"));
        }
    }
    if headers["format"] != "1" {
        return Err(format!("unsupported format `{}`", headers["format"]));
    }
    if headers["area"] != expected_area {
        return Err(format!(
            "area mismatch: expected `{expected_area}`, got `{}`",
            headers["area"]
        ));
    }
    if headers["generator"] != "reference/gen_reference.py" {
        return Err(format!(
            "unexpected generator `{}`",
            headers["generator"]
        ));
    }
    let declared_cases: usize = headers["cases"]
        .parse()
        .map_err(|e| format!("invalid cases count `{}`: {e}", headers["cases"]))?;
    if declared_cases == 0 {
        return Err("cases count must be > 0".to_string());
    }
    if declared_cases != cases.len() {
        return Err(format!(
            "cases count mismatch: header declares {declared_cases}, parsed {}",
            cases.len()
        ));
    }

    Ok(RefFile { headers, cases })
}

pub fn list_ref_areas(dir: &Path) -> Result<Vec<String>, String> {
    let mut areas = Vec::new();
    let entries =
        fs::read_dir(dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry error: {e}"))?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("ref") {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| format!("invalid file name {}", path.display()))?;
            areas.push(stem.to_string());
        }
    }
    areas.sort();
    Ok(areas)
}
