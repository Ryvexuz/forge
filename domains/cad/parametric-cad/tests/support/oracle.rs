use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

use brep_kernel::fixtures::fnv1a_64;
use brep_kernel::math::dist3;
use parametric_cad::model::FeatureId;
use parametric_cad::settings::{
    ParametricConfig, open_safe_under_root, parse_strict_f64, parse_strict_u64, parse_strict_usize,
    read_bounded_utf8_under_root, reject_non_lf_line_breaks, validate_relative_path,
};
use parametric_cad::transaction::PartSession;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceRecord {
    pub case_id: String,
    pub file: String,
    pub author: String,
    pub licence: String,
    pub formula_source: String,
    pub tool_version: String,
    pub bytes: usize,
    pub fnv1a_64: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExpectedRow {
    pub case_id: String,
    pub variant: String,
    pub feature_id: u64,
    pub feature_kind: String,
    pub solid_valid: bool,
    pub face_count: usize,
    pub edge_count: usize,
    pub plane_faces: usize,
    pub cyl_faces: usize,
    pub nurbs_faces: usize,
    pub bbox_min: [f64; 3],
    pub bbox_max: [f64; 3],
    pub volume_mm3: f64,
    pub volume_uncertainty_mm3: f64,
    pub surface_area_mm2: f64,
    pub area_uncertainty_mm2: f64,
    pub centroid: [f64; 3],
    pub witness_point: [f64; 3],
    pub witness_normal: [f64; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct OracleInventory {
    pub provenance: Vec<ProvenanceRecord>,
    pub expected: Vec<ExpectedRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OracleRejection {
    EmptyInventory,
    MissingExpectedRow {
        case_id: String,
        variant: String,
    },
    UnitMismatch {
        expected: String,
        actual: String,
    },
    FeatureCountMismatch {
        expected_solid_features: usize,
        actual_solid_features: usize,
    },
    MissingIntermediateSolid {
        feature_id: u64,
    },
    InvalidSolid {
        feature_id: u64,
        detail: String,
    },
    TopologyCountMismatch {
        feature_id: u64,
        detail: String,
    },
    UncertaintyOutOfBudget {
        feature_id: u64,
        metric: String,
        uncertainty: f64,
        budget: f64,
    },
    BoundsOutOfBudget {
        feature_id: u64,
        detail: String,
    },
    VolumeOutOfBudget {
        feature_id: u64,
        measured: f64,
        reference: f64,
        budget: f64,
    },
    AreaOutOfBudget {
        feature_id: u64,
        measured: f64,
        reference: f64,
        budget: f64,
    },
    CentroidOutOfBudget {
        feature_id: u64,
        detail: String,
    },
    WitnessNormalOutOfBudget {
        feature_id: u64,
        detail: String,
    },
}

pub fn parse_provenance(input: &str) -> Result<Vec<ProvenanceRecord>, String> {
    if input.trim().is_empty() {
        return Err("empty provenance.txt".to_string());
    }
    reject_non_lf_line_breaks(input).map_err(|e| e.to_string())?;

    let mut per_case: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (idx, line) in input.split('\n').enumerate() {
        let ln = idx + 1;
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((rk, rv)) = trimmed.split_once('=') else {
            return Err(format!("provenance line {ln}: expected key = value"));
        };
        let key = rk.trim();
        if !seen.insert(key.to_string()) {
            return Err(format!("provenance line {ln}: duplicate key `{key}`"));
        }
        let val = unquote_trim(rv.trim());
        if let Some(rest) = key.strip_prefix("case.") {
            let Some((cid, field)) = rest.split_once('.') else {
                return Err(format!("provenance line {ln}: invalid case key `{key}`"));
            };
            per_case
                .entry(cid.to_string())
                .or_default()
                .insert(field.to_string(), val);
        }
    }

    if per_case.is_empty() {
        return Err("provenance.txt contains zero case entries".to_string());
    }

    let mut out = Vec::with_capacity(per_case.len());
    for (case_id, fields) in per_case {
        let get = |k: &str| -> Result<String, String> {
            fields
                .get(k)
                .filter(|v| !v.is_empty())
                .cloned()
                .ok_or_else(|| format!("missing `case.{case_id}.{k}`"))
        };
        let file = get("file")?;
        validate_relative_path(&file).map_err(|e| e.to_string())?;
        let author = get("author")?;
        let licence = get("licence")?;
        let formula_source = get("formula_source")?;
        let tool_version = get("tool_version")?;
        let bytes = parse_strict_usize(&get("bytes")?, "bytes").map_err(|e| e.to_string())?;
        let hash_raw = get("fnv1a_64")?;
        let hash = parse_u64_hex(&hash_raw)?;
        out.push(ProvenanceRecord {
            case_id,
            file,
            author,
            licence,
            formula_source,
            tool_version,
            bytes,
            fnv1a_64: hash,
        });
    }
    Ok(out)
}

pub fn parse_expected(input: &str) -> Result<Vec<ExpectedRow>, String> {
    if input.trim().is_empty() {
        return Err("empty expected.tsv".to_string());
    }
    reject_non_lf_line_breaks(input).map_err(|e| e.to_string())?;
    let mut lines = input
        .split('\n')
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty());

    let Some((_, hdr)) = lines.next() else {
        return Err("missing header in expected.tsv".to_string());
    };
    let expected_hdr = "case_id\tvariant\tfeature_id\tfeature_kind\tsolid_valid\tface_count\tedge_count\tplane_faces\tcyl_faces\tnurbs_faces\tbbox_min_x\tbbox_min_y\tbbox_min_z\tbbox_max_x\tbbox_max_y\tbbox_max_z\tvolume_mm3\tvolume_uncertainty_mm3\tsurface_area_mm2\tarea_uncertainty_mm2\tcentroid_x\tcentroid_y\tcentroid_z\twitness_x\twitness_y\twitness_z\twitness_nx\twitness_ny\twitness_nz";
    if hdr != expected_hdr {
        return Err(format!("unexpected expected.tsv header `{hdr}`"));
    }

    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for (idx, line) in lines {
        let ln = idx + 1;
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 29 {
            return Err(format!(
                "line {ln}: expected 29 columns, got {}",
                cols.len()
            ));
        }
        let case_id = cols[0].trim().to_string();
        let variant = cols[1].trim().to_string();
        let feature_id =
            parse_strict_u64(cols[2].trim(), "feature_id").map_err(|e| e.to_string())?;
        if !seen.insert((case_id.clone(), variant.clone(), feature_id)) {
            return Err(format!(
                "duplicate expected.tsv key ({case_id}, {variant}, {feature_id})"
            ));
        }
        let solid_valid = match cols[4].trim() {
            "true" => true,
            "false" => false,
            other => return Err(format!("line {ln}: invalid solid_valid `{other}`")),
        };
        let pu =
            |c: usize, n: &str| parse_strict_usize(cols[c].trim(), n).map_err(|e| e.to_string());
        let pf = |c: usize, n: &str| parse_strict_f64(cols[c].trim(), n).map_err(|e| e.to_string());

        rows.push(ExpectedRow {
            case_id,
            variant,
            feature_id,
            feature_kind: cols[3].trim().to_string(),
            solid_valid,
            face_count: pu(5, "face_count")?,
            edge_count: pu(6, "edge_count")?,
            plane_faces: pu(7, "plane_faces")?,
            cyl_faces: pu(8, "cyl_faces")?,
            nurbs_faces: pu(9, "nurbs_faces")?,
            bbox_min: [
                pf(10, "bbox_min_x")?,
                pf(11, "bbox_min_y")?,
                pf(12, "bbox_min_z")?,
            ],
            bbox_max: [
                pf(13, "bbox_max_x")?,
                pf(14, "bbox_max_y")?,
                pf(15, "bbox_max_z")?,
            ],
            volume_mm3: pf(16, "volume_mm3")?,
            volume_uncertainty_mm3: pf(17, "volume_uncertainty_mm3")?,
            surface_area_mm2: pf(18, "surface_area_mm2")?,
            area_uncertainty_mm2: pf(19, "area_uncertainty_mm2")?,
            centroid: [
                pf(20, "centroid_x")?,
                pf(21, "centroid_y")?,
                pf(22, "centroid_z")?,
            ],
            witness_point: [
                pf(23, "witness_x")?,
                pf(24, "witness_y")?,
                pf(25, "witness_z")?,
            ],
            witness_normal: [
                pf(26, "witness_nx")?,
                pf(27, "witness_ny")?,
                pf(28, "witness_nz")?,
            ],
        });
    }

    if rows.is_empty() {
        return Err("expected.tsv contains zero rows".to_string());
    }
    Ok(rows)
}

pub fn load_and_verify_inventory(
    fixture_dir: &Path,
    config: &ParametricConfig,
) -> Result<OracleInventory, String> {
    let prov_txt =
        read_bounded_utf8_under_root(fixture_dir, "provenance.txt", config.max_config_bytes)
            .map_err(|e| e.to_string())?;
    let provenance = parse_provenance(&prov_txt)?;

    let exp_tsv =
        read_bounded_utf8_under_root(fixture_dir, "expected.tsv", config.max_config_bytes)
            .map_err(|e| e.to_string())?;
    let expected = parse_expected(&exp_tsv)?;

    for p in &provenance {
        let mut f = open_safe_under_root(fixture_dir, &p.file).map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        if buf.len() != p.bytes {
            return Err(format!(
                "fixture `{}` byte length {} != provenance {}",
                p.file,
                buf.len(),
                p.bytes
            ));
        }
        let actual_hash = fnv1a_64(&buf);
        if actual_hash != p.fnv1a_64 {
            return Err(format!(
                "fixture `{}` hash {actual_hash:#018x} != provenance {:#018x}",
                p.file, p.fnv1a_64
            ));
        }
    }

    Ok(OracleInventory {
        provenance,
        expected,
    })
}

pub fn verify_session_against_oracle(
    session: &PartSession,
    case_id: &str,
    variant: &str,
    inventory: &OracleInventory,
) -> Result<(), OracleRejection> {
    if inventory.provenance.is_empty() || inventory.expected.is_empty() {
        return Err(OracleRejection::EmptyInventory);
    }

    let cfg = session.config();
    let brep_cfg = session.brep_config();

    if session.document().unit != cfg.canonical_unit {
        return Err(OracleRejection::UnitMismatch {
            expected: cfg.canonical_unit.clone(),
            actual: session.document().unit.clone(),
        });
    }

    let expected_rows: Vec<&ExpectedRow> = inventory
        .expected
        .iter()
        .filter(|r| r.case_id == case_id && r.variant == variant)
        .collect();
    if expected_rows.is_empty() {
        return Err(OracleRejection::MissingExpectedRow {
            case_id: case_id.to_string(),
            variant: variant.to_string(),
        });
    }

    let doc_solid_count = session
        .document()
        .features
        .iter()
        .filter(|f| f.is_solid_producing())
        .count();
    if doc_solid_count != expected_rows.len() {
        return Err(OracleRejection::FeatureCountMismatch {
            expected_solid_features: expected_rows.len(),
            actual_solid_features: doc_solid_count,
        });
    }

    for row in &expected_rows {
        let fid = FeatureId(row.feature_id);
        let Some(solid) = session.solid(fid) else {
            return Err(OracleRejection::MissingIntermediateSolid {
                feature_id: row.feature_id,
            });
        };

        if let Err(err) = solid.validate(brep_cfg) {
            return Err(OracleRejection::InvalidSolid {
                feature_id: row.feature_id,
                detail: err.to_string(),
            });
        }
        if !row.solid_valid {
            return Err(OracleRejection::InvalidSolid {
                feature_id: row.feature_id,
                detail: "expected solid_valid=false but solid validated".to_string(),
            });
        }

        let counts = solid.surface_type_counts();
        if solid.faces().len() != row.face_count
            || solid.edges().len() != row.edge_count
            || counts.planar != row.plane_faces
            || counts.cylindrical != row.cyl_faces
            || counts.nurbs != row.nurbs_faces
        {
            return Err(OracleRejection::TopologyCountMismatch {
                feature_id: row.feature_id,
                detail: format!(
                    "expected (faces={}, edges={}, plane={}, cyl={}, nurbs={}), got ({}, {}, {}, {}, {})",
                    row.face_count,
                    row.edge_count,
                    row.plane_faces,
                    row.cyl_faces,
                    row.nurbs_faces,
                    solid.faces().len(),
                    solid.edges().len(),
                    counts.planar,
                    counts.cylindrical,
                    counts.nurbs
                ),
            });
        }

        let vol_budget = cfg.volume_abs_tol_mm3 + cfg.volume_rel_tol * row.volume_mm3.abs();
        if row.volume_uncertainty_mm3 >= vol_budget {
            return Err(OracleRejection::UncertaintyOutOfBudget {
                feature_id: row.feature_id,
                metric: "volume_mm3".to_string(),
                uncertainty: row.volume_uncertainty_mm3,
                budget: vol_budget,
            });
        }
        let area_budget = cfg.area_tol_mm2 + 1e-8 * row.surface_area_mm2.abs();
        if row.area_uncertainty_mm2 >= area_budget {
            return Err(OracleRejection::UncertaintyOutOfBudget {
                feature_id: row.feature_id,
                metric: "surface_area_mm2".to_string(),
                uncertainty: row.area_uncertainty_mm2,
                budget: area_budget,
            });
        }

        let bb = solid.bounds().map_err(|e| OracleRejection::InvalidSolid {
            feature_id: row.feature_id,
            detail: e.to_string(),
        })?;
        if dist3(bb.min, row.bbox_min) > cfg.length_tol_mm
            || dist3(bb.max, row.bbox_max) > cfg.length_tol_mm
        {
            return Err(OracleRejection::BoundsOutOfBudget {
                feature_id: row.feature_id,
                detail: format!(
                    "bounds {:?}..{:?} != expected {:?}..{:?}",
                    bb.min, bb.max, row.bbox_min, row.bbox_max
                ),
            });
        }

        let mp = solid
            .mass_properties()
            .map_err(|e| OracleRejection::InvalidSolid {
                feature_id: row.feature_id,
                detail: e.to_string(),
            })?;
        if (mp.volume_mm3 - row.volume_mm3).abs() > vol_budget {
            return Err(OracleRejection::VolumeOutOfBudget {
                feature_id: row.feature_id,
                measured: mp.volume_mm3,
                reference: row.volume_mm3,
                budget: vol_budget,
            });
        }
        if (mp.surface_area_mm2 - row.surface_area_mm2).abs() > area_budget {
            return Err(OracleRejection::AreaOutOfBudget {
                feature_id: row.feature_id,
                measured: mp.surface_area_mm2,
                reference: row.surface_area_mm2,
                budget: area_budget,
            });
        }
        if dist3(mp.centroid_mm, row.centroid) > cfg.length_tol_mm {
            return Err(OracleRejection::CentroidOutOfBudget {
                feature_id: row.feature_id,
                detail: format!(
                    "centroid {:?} != expected {:?}",
                    mp.centroid_mm, row.centroid
                ),
            });
        }

        // Verify witness surface point & outward normal
        let mut witness_ok = false;
        for face in solid.faces() {
            if let Ok(d) = face.surface.signed_distance_abs(row.witness_point)
                && d <= cfg.length_tol_mm
                && let Ok(n) = face
                    .surface
                    .unit_normal_at(row.witness_point, face.same_sense)
                && dist3(n, row.witness_normal) <= cfg.normal_tol
            {
                witness_ok = true;
                break;
            }
        }
        if !witness_ok {
            return Err(OracleRejection::WitnessNormalOutOfBudget {
                feature_id: row.feature_id,
                detail: format!(
                    "no face matched witness point {:?} with normal {:?}",
                    row.witness_point, row.witness_normal
                ),
            });
        }
    }

    // Verify final_solid matches last expected row
    if let Some(last_row) = expected_rows.last() {
        let Some(final_s) = session.final_solid() else {
            return Err(OracleRejection::MissingIntermediateSolid {
                feature_id: last_row.feature_id,
            });
        };
        let expected_s = session.solid(FeatureId(last_row.feature_id)).unwrap();
        if final_s.faces().len() != expected_s.faces().len()
            || final_s.edges().len() != expected_s.edges().len()
        {
            return Err(OracleRejection::TopologyCountMismatch {
                feature_id: last_row.feature_id,
                detail: "final_solid does not match last solid feature".to_string(),
            });
        }
    }

    Ok(())
}

fn unquote_trim(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn parse_u64_hex(s: &str) -> Result<u64, String> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|_| format!("invalid hex `{s}`"))
    } else {
        parse_strict_u64(s, "fnv1a_64").map_err(|e| e.to_string())
    }
}
