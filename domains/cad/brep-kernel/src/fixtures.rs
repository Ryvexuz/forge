use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

use crate::config::{
    BrepConfig, open_safe_under_root, parse_strict_f64, parse_strict_u64, parse_strict_usize,
    reject_non_lf_line_breaks, split_comment_outside_quotes, validate_relative_path,
};
use crate::error::CadError;
use crate::math::{check_finite_f64, within_tol};

pub const FNV1A_64_OFFSET: u64 = foundation::hash::FNV1A64_OFFSET;
pub const FNV1A_64_PRIME: u64 = foundation::hash::FNV1A64_PRIME;

/// 64-bit FNV-1a fixture hash; delegates to [`foundation::hash::fnv1a64`].
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    foundation::hash::fnv1a64(bytes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceEntry {
    pub case_id: String,
    pub file: String,
    pub source: String,
    pub licence: String,
    pub tool_version: String,
    pub bytes: usize,
    pub fnv1a_64: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExpectedCase {
    pub case_id: String,
    pub kind: String,
    pub units: String,
    pub solid_count: usize,
    pub closed_manifold: bool,
    pub bbox_min: [f64; 3],
    pub bbox_max: [f64; 3],
    pub volume_mm3: f64,
    pub volume_uncertainty_mm3: f64,
    pub surface_area_mm2: f64,
    pub area_uncertainty_mm2: f64,
    pub fillet_radius_mm: f64,
    pub expected_normal_tol: f64,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FixtureInventory {
    pub provenance: Vec<ProvenanceEntry>,
    pub expected: Vec<ExpectedCase>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MetricReport {
    pub case_id: String,
    pub metric_name: String,
    pub measured: f64,
    pub reference: f64,
    pub abs_tol: f64,
    pub rel_tol: f64,
}

impl MetricReport {
    pub fn check(&self) -> Result<(), CadError> {
        let m = check_finite_f64(self.measured, &format!("{}.measured", self.metric_name))?;
        let r = check_finite_f64(self.reference, &format!("{}.reference", self.metric_name))?;
        let ok = within_tol(m, r, self.abs_tol, self.rel_tol)?;
        if !ok {
            let budget = self.abs_tol + self.rel_tol * r.abs();
            return Err(CadError::out_of_band(
                &self.metric_name,
                format!(
                    "case `{}` metric `{}`: measured={} vs reference={} (diff={} > budget={budget})",
                    self.case_id,
                    self.metric_name,
                    m,
                    r,
                    (m - r).abs()
                ),
            ));
        }
        Ok(())
    }
}

pub fn compare_against_reference_interval(
    case_id: &str,
    metric_name: &str,
    actual: f64,
    reference: f64,
    interval_half_width: f64,
    abs_tol: f64,
    rel_tol: f64,
) -> Result<(), CadError> {
    let a = check_finite_f64(actual, metric_name)?;
    let r = check_finite_f64(reference, metric_name)?;
    let hw = check_finite_f64(interval_half_width, "interval_half_width")?;
    let at = check_finite_f64(abs_tol, "abs_tol")?;
    let rt = check_finite_f64(rel_tol, "rel_tol")?;
    if hw < 0.0 || at < 0.0 || rt < 0.0 {
        return Err(CadError::out_of_band(
            metric_name,
            "negative tolerance or uncertainty",
        ));
    }
    let budget = at + rt * r.abs();
    if hw >= budget {
        return Err(CadError::out_of_band(
            metric_name,
            format!(
                "case `{case_id}` reference interval half-width {hw} >= budget {budget}"
            ),
        ));
    }
    MetricReport {
        case_id: case_id.to_string(),
        metric_name: metric_name.to_string(),
        measured: a,
        reference: r,
        abs_tol: at,
        rel_tol: rt,
    }
    .check()
}

pub fn read_fixture_bytes(
    fixture_dir: &Path,
    rel_file: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, CadError> {
    let file = open_safe_under_root(fixture_dir, rel_file)?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|err| CadError::io(rel_file.to_string(), err))?;
    if buf.len() > max_bytes {
        return Err(CadError::resource_limit(format!(
            "fixture `{rel_file}` exceeds {max_bytes} bytes"
        )));
    }
    Ok(buf)
}

pub fn read_fixture_utf8(
    fixture_dir: &Path,
    rel_file: &str,
    max_bytes: usize,
) -> Result<String, CadError> {
    let bytes = read_fixture_bytes(fixture_dir, rel_file, max_bytes)?;
    String::from_utf8(bytes)
        .map_err(|_| CadError::invalid_input(rel_file, "fixture is not valid UTF-8"))
}

pub fn parse_provenance_txt(input: &str) -> Result<Vec<ProvenanceEntry>, CadError> {
    if input.trim().is_empty() {
        return Err(CadError::incomplete_artifact("empty provenance.txt"));
    }
    reject_non_lf_line_breaks(input)?;

    let mut per_case: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut seen_keys = BTreeSet::new();

    for (idx, raw_line) in input.split('\n').enumerate() {
        let line_num = idx + 1;
        let stripped = split_comment_outside_quotes(raw_line, line_num)?;
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            return Err(CadError::invalid_input(
                "provenance.txt",
                format!("line {line_num}: expected `key = value`"),
            ));
        };
        let key = raw_key.trim();
        if !seen_keys.insert(key.to_string()) {
            return Err(CadError::invalid_input(
                "provenance.txt",
                format!("line {line_num}: duplicate key `{key}`"),
            ));
        }
        let val = unquote_or_trim(raw_val.trim(), line_num)?;
        if let Some(rest) = key.strip_prefix("case.") {
            let Some((cid, field)) = rest.split_once('.') else {
                return Err(CadError::invalid_input(
                    "provenance.txt",
                    format!("line {line_num}: expected `case.<id>.<field>`, got `{key}`"),
                ));
            };
            if cid.is_empty() || field.is_empty() {
                return Err(CadError::invalid_input(
                    "provenance.txt",
                    format!("line {line_num}: invalid case key `{key}`"),
                ));
            }
            per_case
                .entry(cid.to_string())
                .or_default()
                .insert(field.to_string(), val);
        }
    }

    if per_case.is_empty() {
        return Err(CadError::incomplete_artifact(
            "provenance.txt contains zero `case.<id>.*` entries",
        ));
    }

    let mut entries = Vec::with_capacity(per_case.len());
    for (case_id, fields) in per_case {
        let get = |name: &str| -> Result<String, CadError> {
            fields
                .get(name)
                .filter(|v| !v.is_empty())
                .cloned()
                .ok_or_else(|| {
                    CadError::incomplete_artifact(format!(
                        "provenance.txt missing `case.{case_id}.{name}`"
                    ))
                })
        };
        let file = get("file")?;
        let _ = validate_relative_path(&file)?;
        let source = get("source")?;
        let licence = get("licence")?;
        let tool_version = get("tool_version")?;
        let bytes = parse_strict_usize(&get("bytes")?, "provenance.bytes")?;
        let fnv_raw = get("fnv1a_64")?;
        let fnv1a_64 = parse_u64_hex_or_dec(&fnv_raw, "provenance.fnv1a_64")?;
        entries.push(ProvenanceEntry {
            case_id,
            file,
            source,
            licence,
            tool_version,
            bytes,
            fnv1a_64,
        });
    }
    Ok(entries)
}

pub fn parse_expected_tsv(input: &str) -> Result<Vec<ExpectedCase>, CadError> {
    if input.trim().is_empty() {
        return Err(CadError::incomplete_artifact("empty expected.tsv"));
    }
    reject_non_lf_line_breaks(input)?;

    let mut lines = input
        .split('\n')
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty());

    let Some((_, header_line)) = lines.next() else {
        return Err(CadError::incomplete_artifact("missing header in expected.tsv"));
    };
    let expected_header = "case_id\tkind\tunits\tsolid_count\tclosed_manifold\tbbox_min_x\tbbox_min_y\tbbox_min_z\tbbox_max_x\tbbox_max_y\tbbox_max_z\tvolume_mm3\tvolume_uncertainty_mm3\tsurface_area_mm2\tarea_uncertainty_mm2\tfillet_radius_mm\texpected_normal_tol\tnotes";
    if header_line != expected_header {
        return Err(CadError::invalid_input(
            "expected.tsv",
            format!("unexpected header `{header_line}`"),
        ));
    }

    let mut cases = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for (idx, line) in lines {
        let line_num = idx + 1;
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 18 {
            return Err(CadError::invalid_input(
                "expected.tsv",
                format!("line {line_num}: expected 18 columns, got {}", cols.len()),
            ));
        }
        let case_id = cols[0].trim().to_string();
        if case_id.is_empty() || !seen_ids.insert(case_id.clone()) {
            return Err(CadError::invalid_input(
                "expected.tsv",
                format!("line {line_num}: empty or duplicate case_id `{case_id}`"),
            ));
        }
        let closed_manifold = match cols[4].trim() {
            "true" | "1" => true,
            "false" | "0" => false,
            other => {
                return Err(CadError::invalid_input(
                    "expected.tsv",
                    format!("line {line_num}: invalid closed_manifold `{other}`"),
                ));
            }
        };
        let pf = |col: usize, name: &str| parse_strict_f64(cols[col].trim(), name);
        cases.push(ExpectedCase {
            case_id,
            kind: cols[1].trim().to_string(),
            units: cols[2].trim().to_string(),
            solid_count: parse_strict_usize(cols[3].trim(), "solid_count")?,
            closed_manifold,
            bbox_min: [pf(5, "bbox_min_x")?, pf(6, "bbox_min_y")?, pf(7, "bbox_min_z")?],
            bbox_max: [pf(8, "bbox_max_x")?, pf(9, "bbox_max_y")?, pf(10, "bbox_max_z")?],
            volume_mm3: pf(11, "volume_mm3")?,
            volume_uncertainty_mm3: pf(12, "volume_uncertainty_mm3")?,
            surface_area_mm2: pf(13, "surface_area_mm2")?,
            area_uncertainty_mm2: pf(14, "area_uncertainty_mm2")?,
            fillet_radius_mm: pf(15, "fillet_radius_mm")?,
            expected_normal_tol: pf(16, "expected_normal_tol")?,
            notes: cols[17].trim().to_string(),
        });
    }

    if cases.is_empty() {
        return Err(CadError::incomplete_artifact("expected.tsv has zero cases"));
    }
    Ok(cases)
}

pub fn verify_fixture_inventory(
    fixture_dir: &Path,
    config: &BrepConfig,
) -> Result<FixtureInventory, CadError> {
    let prov_text = read_fixture_utf8(fixture_dir, "provenance.txt", config.max_config_bytes)?;
    let provenance = parse_provenance_txt(&prov_text)?;

    let exp_text = read_fixture_utf8(fixture_dir, "expected.tsv", config.max_config_bytes)?;
    let expected = parse_expected_tsv(&exp_text)?;

    for entry in &provenance {
        let bytes = read_fixture_bytes(fixture_dir, &entry.file, config.max_input_bytes)?;
        if bytes.is_empty() {
            return Err(CadError::incomplete_artifact(format!(
                "fixture `{}` is empty",
                entry.file
            )));
        }
        if bytes.len() != entry.bytes {
            return Err(CadError::incomplete_artifact(format!(
                "fixture `{}` byte length {} != provenance {}",
                entry.file,
                bytes.len(),
                entry.bytes
            )));
        }
        let actual_hash = fnv1a_64(&bytes);
        if actual_hash != entry.fnv1a_64 {
            return Err(CadError::incomplete_artifact(format!(
                "fixture `{}` fnv1a_64 {actual_hash:#018x} != provenance {:#018x}",
                entry.file, entry.fnv1a_64
            )));
        }
    }

    Ok(FixtureInventory {
        provenance,
        expected,
    })
}

fn unquote_or_trim(raw: &str, line_num: usize) -> Result<String, CadError> {
    if raw.starts_with('"') {
        if raw.len() < 2 || !raw.ends_with('"') {
            return Err(CadError::invalid_input(
                "provenance.txt",
                format!("line {line_num}: unterminated quote"),
            ));
        }
        Ok(raw[1..raw.len() - 1].to_string())
    } else {
        Ok(raw.to_string())
    }
}

fn parse_u64_hex_or_dec(raw: &str, field: &str) -> Result<u64, CadError> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|_| {
            CadError::invalid_input(field, format!("invalid hex u64 `{raw}`"))
        })
    } else if raw.len() == 16 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        u64::from_str_radix(raw, 16).map_err(|_| {
            CadError::invalid_input(field, format!("invalid hex u64 `{raw}`"))
        })
    } else {
        parse_strict_u64(raw, field)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FNV reference vectors (Noll, `test_fnv.c`); the public `fnv1a_64` must keep matching them.
    #[test]
    fn fnv1a_64_matches_published_vectors() {
        assert_eq!(FNV1A_64_OFFSET, 0xcbf2_9ce4_8422_2325);
        assert_eq!(FNV1A_64_PRIME, 0x100_0000_01b3);
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(
            fnv1a_64(&[0xff, 0x00, 0x80]),
            foundation::hash::fnv1a64(&[0xff, 0x00, 0x80])
        );
    }

    #[test]
    fn metric_report_and_interval_comparator_reject_bad_and_non_finite() {
        assert!(MetricReport {
            case_id: "box".into(),
            metric_name: "vol".into(),
            measured: 24000.0,
            reference: 24000.0,
            abs_tol: 1e-4,
            rel_tol: 1e-8,
        }
        .check()
        .is_ok());

        // Negative control: out-of-budget difference must fail
        assert!(MetricReport {
            case_id: "box".into(),
            metric_name: "vol".into(),
            measured: 24001.0,
            reference: 24000.0,
            abs_tol: 1e-4,
            rel_tol: 1e-8,
        }
        .check()
        .is_err());

        // Non-finite must fail
        assert!(MetricReport {
            case_id: "box".into(),
            metric_name: "vol".into(),
            measured: f64::NAN,
            reference: 24000.0,
            abs_tol: 1e-4,
            rel_tol: 1e-8,
        }
        .check()
        .is_err());

        // Interval half-width >= budget must fail
        assert!(compare_against_reference_interval(
            "box",
            "vol",
            24000.0,
            24000.0,
            1.0,
            1e-4,
            1e-8,
        )
        .is_err());
    }
}
