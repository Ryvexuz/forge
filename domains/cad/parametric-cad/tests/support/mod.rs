#[allow(dead_code)]
pub mod oracle;

use std::path::{Path, PathBuf};

use brep_kernel::brep::TopoRole;
use parametric_cad::codec::decode_document;
use parametric_cad::history::Command;
use parametric_cad::model::{
    ChamferSpec, DimensionAxis, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, FilletSpec,
    PartDocument, RevolveSpec, SemanticRef, SketchConstraint, SketchPlane, SketchPoint,
    SketchSegment, SketchSpec,
};
use parametric_cad::settings::{
    ParametricConfig, ParametricError, parse_strict_f64, parse_strict_u64,
    read_bounded_utf8_under_root, reject_non_lf_line_breaks,
};
use parametric_cad::transaction::PartSession;

#[allow(dead_code)]
pub fn load_config() -> (PathBuf, ParametricConfig) {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = ParametricConfig::load_from_crate_dir(&crate_dir)
        .expect("load parametric-cad broadsword.toml");
    (crate_dir, cfg)
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct CaseFixture {
    pub case_id: String,
    pub units: String,
    pub edit_feature_id: u64,
    pub edit_dim_name: String,
    pub baseline_dim_mm: f64,
    pub edited_dim_mm: f64,
    pub invalid_missing_ref_dim_mm: f64,
    pub pcad_doc: String,
}

#[allow(dead_code)]
pub fn load_case_fixture(
    fixture_dir: &Path,
    filename: &str,
    config: &ParametricConfig,
) -> Result<CaseFixture, ParametricError> {
    let raw = read_bounded_utf8_under_root(fixture_dir, filename, config.max_input_bytes)?;
    reject_non_lf_line_breaks(&raw)?;
    let (hdr, body) = raw.split_once("\n--- PCAD_V1 ---\n").ok_or_else(|| {
        ParametricError::invalid_input(filename, "missing `--- PCAD_V1 ---` delimiter")
    })?;

    let mut kv = std::collections::BTreeMap::new();
    for (idx, line) in hdr.split('\n').enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (k, v) = trimmed.split_once('=').ok_or_else(|| {
            ParametricError::invalid_input(
                filename,
                format!("line {}: expected key = value", idx + 1),
            )
        })?;
        kv.insert(k.trim().to_string(), unquote(v.trim()));
    }

    let req = |k: &str| -> Result<String, ParametricError> {
        kv.get(k)
            .cloned()
            .ok_or_else(|| ParametricError::invalid_input(filename, format!("missing `{k}`")))
    };

    let schema = parse_strict_u64(&req("schema")?, "case.schema")?;
    if schema != 1 {
        return Err(ParametricError::unsupported_format(format!(
            "unsupported case schema {schema}"
        )));
    }
    let case_id = req("case_id")?;
    let units = req("units")?;
    let edit_feature_id = parse_strict_u64(&req("edit_feature_id")?, "case.edit_feature_id")?;
    let edit_dim_name = req("edit_dim_name")?;
    let baseline_dim_mm = parse_strict_f64(&req("baseline_dim_mm")?, "case.baseline_dim_mm")?;
    let edited_dim_mm = parse_strict_f64(&req("edited_dim_mm")?, "case.edited_dim_mm")?;
    let invalid_missing_ref_dim_mm = parse_strict_f64(
        &req("invalid_missing_ref_dim_mm")?,
        "case.invalid_missing_ref_dim_mm",
    )?;

    Ok(CaseFixture {
        case_id,
        units,
        edit_feature_id,
        edit_dim_name,
        baseline_dim_mm,
        edited_dim_mm,
        invalid_missing_ref_dim_mm,
        pcad_doc: body.to_string(),
    })
}

#[allow(dead_code)]
pub fn session_from_case_with_history(
    case: &CaseFixture,
    config: &ParametricConfig,
) -> Result<PartSession, ParametricError> {
    let (doc, _) = decode_document(&case.pcad_doc, config)?;
    let mut session = PartSession::new(config.clone())?;
    for node in doc.features {
        session.apply_command(Command::AddFeature(node))?;
    }
    Ok(session)
}

#[allow(dead_code)]
pub fn rect_sketch_node(id: u64, w: f64, d: f64) -> FeatureNode {
    FeatureNode {
        id: FeatureId(id),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::XY,
            points: vec![
                SketchPoint {
                    id: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchPoint {
                    id: 1,
                    x: w,
                    y: 0.0,
                },
                SketchPoint { id: 2, x: w, y: d },
                SketchPoint {
                    id: 3,
                    x: 0.0,
                    y: d,
                },
            ],
            segments: vec![
                SketchSegment {
                    id: 0,
                    start: 0,
                    end: 1,
                },
                SketchSegment {
                    id: 1,
                    start: 1,
                    end: 2,
                },
                SketchSegment {
                    id: 2,
                    start: 2,
                    end: 3,
                },
                SketchSegment {
                    id: 3,
                    start: 3,
                    end: 0,
                },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint {
                    point: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: "w".into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: w,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "d".into(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Y,
                    value_mm: d,
                },
                SketchConstraint::Horizontal { p1: 3, p2: 2 },
                SketchConstraint::Vertical { p1: 0, p2: 3 },
            ],
        }),
    }
}

#[allow(dead_code)]
pub fn build_mixed_commands(r2: f64) -> Vec<Command> {
    let r1 = 30.0;
    let h1 = 10.0;
    let h2 = 12.0;

    let f1 = FeatureNode {
        id: FeatureId(1),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::XY,
            points: vec![
                SketchPoint {
                    id: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchPoint {
                    id: 1,
                    x: r1,
                    y: 0.0,
                },
                SketchPoint {
                    id: 2,
                    x: r1,
                    y: h1,
                },
                SketchPoint {
                    id: 3,
                    x: r2,
                    y: h1,
                },
                SketchPoint {
                    id: 4,
                    x: r2,
                    y: h1 + h2,
                },
                SketchPoint {
                    id: 5,
                    x: 0.0,
                    y: h1 + h2,
                },
            ],
            segments: vec![
                SketchSegment {
                    id: 0,
                    start: 0,
                    end: 1,
                },
                SketchSegment {
                    id: 1,
                    start: 1,
                    end: 2,
                },
                SketchSegment {
                    id: 2,
                    start: 2,
                    end: 3,
                },
                SketchSegment {
                    id: 3,
                    start: 3,
                    end: 4,
                },
                SketchSegment {
                    id: 4,
                    start: 4,
                    end: 5,
                },
                SketchSegment {
                    id: 5,
                    start: 5,
                    end: 0,
                },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint {
                    point: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: "R1".into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: r1,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "H1".into(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Y,
                    value_mm: h1,
                },
                SketchConstraint::Horizontal { p1: 2, p2: 3 },
                SketchConstraint::NamedDimension {
                    name: "R2".into(),
                    p1: 0,
                    p2: 3,
                    axis: DimensionAxis::X,
                    value_mm: r2,
                },
                SketchConstraint::Vertical { p1: 3, p2: 4 },
                SketchConstraint::NamedDimension {
                    name: "H2".into(),
                    p1: 3,
                    p2: 4,
                    axis: DimensionAxis::Y,
                    value_mm: h2,
                },
                SketchConstraint::Horizontal { p1: 4, p2: 5 },
                SketchConstraint::Vertical { p1: 0, p2: 5 },
            ],
        }),
    };

    let f2 = FeatureNode {
        id: FeatureId(2),
        kind: FeatureKind::Revolve(RevolveSpec {
            sketch: FeatureId(1),
            axis_origin: [0.0, 0.0],
            axis_dir: [0.0, 1.0],
            angle_deg: 360.0,
        }),
    };

    let f3 = FeatureNode {
        id: FeatureId(3),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::OnParentFace {
                parent: FeatureId(2),
                face: SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(2),
                    role: TopoRole::CapEnd,
                    local_id: 0,
                },
            },
            points: vec![
                SketchPoint {
                    id: 0,
                    x: -7.0,
                    y: -6.0,
                },
                SketchPoint {
                    id: 1,
                    x: 7.0,
                    y: -6.0,
                },
                SketchPoint {
                    id: 2,
                    x: 7.0,
                    y: 6.0,
                },
                SketchPoint {
                    id: 3,
                    x: -7.0,
                    y: 6.0,
                },
            ],
            segments: vec![
                SketchSegment {
                    id: 0,
                    start: 0,
                    end: 1,
                },
                SketchSegment {
                    id: 1,
                    start: 1,
                    end: 2,
                },
                SketchSegment {
                    id: 2,
                    start: 2,
                    end: 3,
                },
                SketchSegment {
                    id: 3,
                    start: 3,
                    end: 0,
                },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint {
                    point: 0,
                    x: -7.0,
                    y: -6.0,
                },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: "boss_w".into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: 14.0,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "boss_d".into(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Y,
                    value_mm: 12.0,
                },
                SketchConstraint::Horizontal { p1: 3, p2: 2 },
                SketchConstraint::Vertical { p1: 0, p2: 3 },
            ],
        }),
    };

    let f4 = FeatureNode {
        id: FeatureId(4),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(3),
            base_solid: Some(FeatureId(2)),
            attach_face: Some(SemanticRef::FaceByProvenance {
                owner_feature: FeatureId(2),
                role: TopoRole::CapEnd,
                local_id: 0,
            }),
            height_mm: 10.0,
            height_dim_name: Some("boss_h".into()),
            direction_sign: 1,
        }),
    };

    let f5 = FeatureNode {
        id: FeatureId(5),
        kind: FeatureKind::Fillet(FilletSpec {
            target_solid: FeatureId(4),
            edge: SemanticRef::EdgeBySharedFaces {
                face_a: Box::new(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(4),
                    role: TopoRole::BossWall(0),
                    local_id: 0,
                }),
                face_b: Box::new(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(4),
                    role: TopoRole::BossWall(1),
                    local_id: 1,
                }),
                tag: None,
            },
            radius_mm: 2.0,
        }),
    };

    let f6 = FeatureNode {
        id: FeatureId(6),
        kind: FeatureKind::Chamfer(ChamferSpec {
            target_solid: FeatureId(5),
            edge: SemanticRef::EdgeBySharedFaces {
                face_a: Box::new(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(4),
                    role: TopoRole::BossWall(2),
                    local_id: 2,
                }),
                face_b: Box::new(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(4),
                    role: TopoRole::BossWall(3),
                    local_id: 3,
                }),
                tag: None,
            },
            distance_mm: 1.5,
        }),
    };

    vec![
        Command::AddFeature(f1),
        Command::AddFeature(f2),
        Command::AddFeature(f3),
        Command::AddFeature(f4),
        Command::AddFeature(f5),
        Command::AddFeature(f6),
    ]
}

#[allow(dead_code)]
pub fn doc_from_features(features: Vec<FeatureNode>) -> PartDocument {
    PartDocument {
        unit: "mm".to_string(),
        suppressed: Default::default(),
        revision: 0,
        features,
    }
}

fn unquote(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}
