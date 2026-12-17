use std::collections::{BTreeMap, BTreeSet};

use brep_kernel::brep::TopoRole;

use crate::history::{Command, CommandHistory};
use crate::model::{
    BooleanOpKind, BooleanSpec, ChamferSpec, CircleSketchSpec, ConstrainedSketchSpec, CylinderEnd,
    DimensionAxis, EdgeSelector, ExtrudeCutSpec, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode,
    FilletSetSpec, FilletSpec, GeometricConstraint, HoleSpec, PartDocument, ProfileSegment2D,
    ProfileSketchSpec, RevolveSpec, SemanticRef, SketchConstraint, SketchPlane, SketchPoint,
    SketchSegment, SketchSpec, validate_identifier,
};
use crate::schedule::validate_dag;
use crate::settings::{
    ParametricConfig, ParametricError, parse_strict_f64, parse_strict_u64, parse_strict_usize,
    reject_non_lf_line_breaks,
};

const MAGIC_DOC: &str = "PCAD_V1";
const END_DOC: &str = "END_PCAD_V1";
const MAGIC_HIST: &str = "PCAD_HIST_V1";
const END_HIST: &str = "END_PCAD_HIST_V1";

pub fn encode_document(
    doc: &PartDocument,
    history: &CommandHistory,
    config: &ParametricConfig,
) -> Result<String, ParametricError> {
    doc.validate(config)?;
    validate_dag(doc, config)?;
    history.validate(config)?;

    let mut lines: Vec<String> = Vec::new();
    lines.push(MAGIC_DOC.to_string());
    // Keep the legacy wire representation byte-for-byte when nothing is suppressed.
    let mut suppression = String::new();
    if !doc.suppressed.is_empty() {
        let roots: Vec<_> = doc.suppressed.iter().map(|id| id.0.to_string()).collect();
        suppression = format!(" suppressed={}", roots.join(","));
    }
    lines.push(format!(
        "DOC version={} unit={} revision={} cursor={} feature_count={} history_count={}{suppression}",
        config.doc_format_version,
        doc.unit,
        doc.revision,
        history.cursor(),
        doc.features.len(),
        history.entries().len()
    ));

    for node in &doc.features {
        encode_feature_node(node, "", config, &mut lines)?;
    }

    for (idx, cmd) in history.entries().iter().enumerate() {
        encode_history_entry(idx, cmd, config, &mut lines)?;
    }

    lines.push(END_DOC.to_string());
    let mut out = lines.join("\n");
    out.push('\n');

    if out.len() as u64 > config.max_output_bytes {
        return Err(ParametricError::resource_limit(format!(
            "encoded PCAD_V1 document {} bytes exceeds max_output_bytes={}",
            out.len(),
            config.max_output_bytes
        )));
    }
    Ok(out)
}

pub fn decode_document(
    input: &str,
    config: &ParametricConfig,
) -> Result<(PartDocument, CommandHistory), ParametricError> {
    validate_wire_text(input, config)?;

    let lines = split_wire_lines(input)?;
    if lines.len() < 3 {
        return Err(ParametricError::unsupported_format(
            "PCAD_V1 document too short",
        ));
    }
    if lines[0] != MAGIC_DOC {
        return Err(ParametricError::unsupported_format(format!(
            "expected `{MAGIC_DOC}` magic, got `{}`",
            lines[0]
        )));
    }

    let doc_kv = parse_record_kv(lines[1], "DOC", 2)?;
    let version = parse_strict_u64(req_field(&doc_kv, "version", 2)?, "DOC.version")?;
    if version != config.doc_format_version as u64 {
        return Err(ParametricError::unsupported_format(format!(
            "unsupported PCAD version {version}, expected {}",
            config.doc_format_version
        )));
    }
    let unit = req_field(&doc_kv, "unit", 2)?.to_string();
    if unit != config.canonical_unit {
        return Err(ParametricError::unsupported_format(format!(
            "unsupported unit `{unit}`, expected `{}`",
            config.canonical_unit
        )));
    }
    let revision = parse_strict_u64(req_field(&doc_kv, "revision", 2)?, "DOC.revision")?;
    let cursor = parse_strict_usize(req_field(&doc_kv, "cursor", 2)?, "DOC.cursor")?;
    let feature_count =
        parse_strict_usize(req_field(&doc_kv, "feature_count", 2)?, "DOC.feature_count")?;
    let history_count =
        parse_strict_usize(req_field(&doc_kv, "history_count", 2)?, "DOC.history_count")?;
    ensure_no_extra_fields(
        &doc_kv,
        &[
            "version",
            "unit",
            "revision",
            "cursor",
            "feature_count",
            "suppressed",
            "history_count",
        ],
        "DOC",
        2,
    )?;

    if feature_count > config.max_features {
        return Err(ParametricError::resource_limit(format!(
            "feature_count {feature_count} exceeds max_features={}",
            config.max_features
        )));
    }
    if history_count > config.max_history_entries {
        return Err(ParametricError::resource_limit(format!(
            "history_count {history_count} exceeds max_history_entries={}",
            config.max_history_entries
        )));
    }
    if cursor > history_count {
        return Err(ParametricError::history(format!(
            "cursor {cursor} > history_count {history_count}"
        )));
    }

    let mut suppressed = BTreeSet::new();
    if let Some(roots) = doc_kv.get("suppressed") {
        for token in roots.split(',') {
            let id = FeatureId(parse_strict_u64(token, "DOC.suppressed")?);
            if !suppressed.insert(id) || suppressed.len() > feature_count {
                return Err(ParametricError::invalid_input(
                    "DOC.suppressed",
                    "duplicate or excess suppression roots",
                ));
            }
        }
    }
    let mut pos = 2usize;
    let mut features = Vec::with_capacity(feature_count);
    for _ in 0..feature_count {
        let node = parse_feature_node(&lines, &mut pos, config)?;
        features.push(node);
    }

    let mut entries = Vec::with_capacity(history_count);
    for expected_idx in 0..history_count {
        let cmd = parse_history_entry(&lines, &mut pos, expected_idx, config)?;
        entries.push(cmd);
    }

    if pos >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            format!("missing `{END_DOC}` terminator"),
        ));
    }
    if lines[pos] != END_DOC {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            format!(
                "line {}: expected `{END_DOC}` (count mismatch or unexpected record `{}`)",
                pos + 1,
                lines[pos]
            ),
        ));
    }
    if pos + 1 != lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            format!("trailing junk after `{END_DOC}` at line {}", pos + 2),
        ));
    }

    let doc = PartDocument {
        suppressed,
        unit,
        revision,
        features,
    };
    doc.validate(config)?;
    validate_dag(&doc, config)?;

    let history = CommandHistory::from_parts(entries, cursor, config)?;
    Ok((doc, history))
}

pub fn encode_history_log(
    history: &CommandHistory,
    config: &ParametricConfig,
) -> Result<String, ParametricError> {
    history.validate(config)?;
    let mut lines = Vec::new();
    lines.push(MAGIC_HIST.to_string());
    lines.push(format!(
        "HISTORY version={} cursor={} count={}",
        config.doc_format_version,
        history.cursor(),
        history.entries().len()
    ));
    for (idx, cmd) in history.entries().iter().enumerate() {
        encode_history_entry(idx, cmd, config, &mut lines)?;
    }
    lines.push(END_HIST.to_string());
    let mut out = lines.join("\n");
    out.push('\n');
    if out.len() as u64 > config.max_output_bytes {
        return Err(ParametricError::resource_limit(format!(
            "encoded history log {} bytes exceeds max_output_bytes={}",
            out.len(),
            config.max_output_bytes
        )));
    }
    Ok(out)
}

pub fn decode_history_log(
    input: &str,
    config: &ParametricConfig,
) -> Result<CommandHistory, ParametricError> {
    validate_wire_text(input, config)?;
    let lines = split_wire_lines(input)?;
    if lines.len() < 3 {
        return Err(ParametricError::unsupported_format("history log too short"));
    }
    if lines[0] != MAGIC_HIST {
        return Err(ParametricError::unsupported_format(format!(
            "expected `{MAGIC_HIST}` magic, got `{}`",
            lines[0]
        )));
    }
    let kv = parse_record_kv(lines[1], "HISTORY", 2)?;
    let version = parse_strict_u64(req_field(&kv, "version", 2)?, "HISTORY.version")?;
    if version != config.doc_format_version as u64 {
        return Err(ParametricError::unsupported_format(format!(
            "unsupported history version {version}"
        )));
    }
    let cursor = parse_strict_usize(req_field(&kv, "cursor", 2)?, "HISTORY.cursor")?;
    let count = parse_strict_usize(req_field(&kv, "count", 2)?, "HISTORY.count")?;
    ensure_no_extra_fields(&kv, &["version", "cursor", "count"], "HISTORY", 2)?;
    if count > config.max_history_entries {
        return Err(ParametricError::resource_limit(format!(
            "history count {count} exceeds max_history_entries={}",
            config.max_history_entries
        )));
    }
    if cursor > count {
        return Err(ParametricError::history(format!(
            "cursor {cursor} > count {count}"
        )));
    }
    let mut pos = 2usize;
    let mut entries = Vec::with_capacity(count);
    for idx in 0..count {
        entries.push(parse_history_entry(&lines, &mut pos, idx, config)?);
    }
    if pos >= lines.len() || lines[pos] != END_HIST {
        return Err(ParametricError::invalid_input(
            "PCAD_HIST_V1",
            format!("expected `{END_HIST}` terminator"),
        ));
    }
    if pos + 1 != lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_HIST_V1",
            "trailing junk after END_PCAD_HIST_V1",
        ));
    }
    CommandHistory::from_parts(entries, cursor, config)
}

fn validate_wire_text(input: &str, config: &ParametricConfig) -> Result<(), ParametricError> {
    if input.is_empty() {
        return Err(ParametricError::invalid_input("PCAD_V1", "empty input"));
    }
    if input.len() > config.max_input_bytes {
        return Err(ParametricError::resource_limit(format!(
            "input {} bytes exceeds max_input_bytes={}",
            input.len(),
            config.max_input_bytes
        )));
    }
    reject_non_lf_line_breaks(input)?;
    for (idx, ch) in input.char_indices() {
        if ch != '\n' && ch.is_control() {
            return Err(ParametricError::invalid_input(
                "PCAD_V1",
                format!("disallowed control char U+{:04X} at byte {idx}", ch as u32),
            ));
        }
    }
    Ok(())
}

fn split_wire_lines(input: &str) -> Result<Vec<&str>, ParametricError> {
    let stripped = input.strip_suffix('\n').unwrap_or(input);
    let lines: Vec<&str> = stripped.split('\n').collect();
    for (i, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            return Err(ParametricError::invalid_input(
                "PCAD_V1",
                format!("unexpected blank line at line {}", i + 1),
            ));
        }
    }
    Ok(lines)
}

fn encode_feature_node(
    node: &FeatureNode,
    indent: &str,
    config: &ParametricConfig,
    lines: &mut Vec<String>,
) -> Result<(), ParametricError> {
    node.validate(config)?;
    let sub_indent = format!("{indent}  ");
    match &node.kind {
        FeatureKind::Sketch(s) => {
            let plane_hdr = match &s.plane {
                SketchPlane::XY => "plane=XY".to_string(),
                SketchPlane::XZ => "plane=XZ".to_string(),
                SketchPlane::YZ => "plane=YZ".to_string(),
                SketchPlane::OnParentFace { parent, .. } => {
                    format!("plane=ON_FACE parent={}", parent.0)
                }
            };
            lines.push(format!(
                "{indent}FEATURE id={} kind=SKETCH {plane_hdr} points={} segs={} constraints={}",
                node.id.0,
                s.points.len(),
                s.segments.len(),
                s.constraints.len()
            ));
            if let SketchPlane::OnParentFace { face, .. } = &s.plane {
                lines.push(format!(
                    "{sub_indent}SEMREF target=PLANE ref={}",
                    encode_semref(face)
                ));
            }
            for pt in &s.points {
                lines.push(format!(
                    "{sub_indent}POINT id={} x={} y={}",
                    pt.id,
                    fmt_f64(pt.x),
                    fmt_f64(pt.y)
                ));
            }
            for seg in &s.segments {
                lines.push(format!(
                    "{sub_indent}SEG id={} start={} end={}",
                    seg.id, seg.start, seg.end
                ));
            }
            for c in &s.constraints {
                match c {
                    SketchConstraint::FixedPoint { point, x, y } => {
                        lines.push(format!(
                            "{sub_indent}CONSTRAINT kind=FIXED point={point} x={} y={}",
                            fmt_f64(*x),
                            fmt_f64(*y)
                        ));
                    }
                    SketchConstraint::Coincident { p1, p2 } => {
                        lines.push(format!(
                            "{sub_indent}CONSTRAINT kind=COINCIDENT p1={p1} p2={p2}"
                        ));
                    }
                    SketchConstraint::Horizontal { p1, p2 } => {
                        lines.push(format!(
                            "{sub_indent}CONSTRAINT kind=HORIZONTAL p1={p1} p2={p2}"
                        ));
                    }
                    SketchConstraint::Vertical { p1, p2 } => {
                        lines.push(format!(
                            "{sub_indent}CONSTRAINT kind=VERTICAL p1={p1} p2={p2}"
                        ));
                    }
                    SketchConstraint::DistanceX { p1, p2, value_mm } => {
                        lines.push(format!(
                            "{sub_indent}CONSTRAINT kind=DIST_X p1={p1} p2={p2} value_mm={}",
                            fmt_f64(*value_mm)
                        ));
                    }
                    SketchConstraint::DistanceY { p1, p2, value_mm } => {
                        lines.push(format!(
                            "{sub_indent}CONSTRAINT kind=DIST_Y p1={p1} p2={p2} value_mm={}",
                            fmt_f64(*value_mm)
                        ));
                    }
                    SketchConstraint::Distance { p1, p2, value_mm } => {
                        lines.push(format!(
                            "{sub_indent}CONSTRAINT kind=DIST p1={p1} p2={p2} value_mm={}",
                            fmt_f64(*value_mm)
                        ));
                    }
                    SketchConstraint::NamedDimension {
                        name,
                        p1,
                        p2,
                        axis,
                        value_mm,
                    } => {
                        let ax = match axis {
                            DimensionAxis::X => "X",
                            DimensionAxis::Y => "Y",
                            DimensionAxis::Euclidean => "EUCLIDEAN",
                        };
                        lines.push(format!(
                            "{sub_indent}DIM name=\"{name}\" p1={p1} p2={p2} axis={ax} value_mm={}",
                            fmt_f64(*value_mm)
                        ));
                    }
                }
            }
        }
        FeatureKind::ConstrainedSketch(cs) => {
            lines.push(format!(
                "{indent}FEATURE id={} kind=CONSTRAINED_SKETCH {} points={} segs={} constraints={}",
                node.id.0,
                encode_plane_hdr(&cs.plane),
                cs.points.len(),
                cs.segments.len(),
                cs.constraints.len()
            ));
            if let SketchPlane::OnParentFace { face, .. } = &cs.plane {
                lines.push(format!(
                    "{sub_indent}SEMREF target=PLANE ref={}",
                    encode_semref(face)
                ));
            }
            for pt in &cs.points {
                lines.push(format!(
                    "{sub_indent}POINT id={} x={} y={}",
                    pt.id,
                    fmt_f64(pt.x),
                    fmt_f64(pt.y)
                ));
            }
            for seg in &cs.segments {
                lines.push(format!(
                    "{sub_indent}SEG id={} start={} end={}",
                    seg.id, seg.start, seg.end
                ));
            }
            for c in &cs.constraints {
                lines.push(encode_gcon(&sub_indent, c));
            }
        }
        FeatureKind::Extrude(e) => {
            let base = match e.base_solid {
                Some(b) => b.0.to_string(),
                None => "NONE".to_string(),
            };
            let hdim = match &e.height_dim_name {
                Some(n) => format!("\"{n}\""),
                None => "NONE".to_string(),
            };
            lines.push(format!(
                "{indent}FEATURE id={} kind=EXTRUDE sketch={} base_solid={base} height_mm={} direction_sign={} height_dim={hdim}",
                node.id.0,
                e.sketch.0,
                fmt_f64(e.height_mm),
                e.direction_sign
            ));
            if let Some(face_ref) = &e.attach_face {
                lines.push(format!(
                    "{sub_indent}SEMREF target=ATTACH_FACE ref={}",
                    encode_semref(face_ref)
                ));
            }
        }
        FeatureKind::Revolve(r) => {
            lines.push(format!(
                "{indent}FEATURE id={} kind=REVOLVE sketch={} axis_ox={} axis_oy={} axis_dx={} axis_dy={} angle_deg={}",
                node.id.0,
                r.sketch.0,
                fmt_f64(r.axis_origin[0]),
                fmt_f64(r.axis_origin[1]),
                fmt_f64(r.axis_dir[0]),
                fmt_f64(r.axis_dir[1]),
                fmt_f64(r.angle_deg)
            ));
        }
        FeatureKind::Fillet(f) => {
            lines.push(format!(
                "{indent}FEATURE id={} kind=FILLET target_solid={} radius_mm={}",
                node.id.0,
                f.target_solid.0,
                fmt_f64(f.radius_mm)
            ));
            lines.push(format!(
                "{sub_indent}SEMREF target=EDGE ref={}",
                encode_semref(&f.edge)
            ));
        }
        FeatureKind::Chamfer(c) => {
            lines.push(format!(
                "{indent}FEATURE id={} kind=CHAMFER target_solid={} distance_mm={}",
                node.id.0,
                c.target_solid.0,
                fmt_f64(c.distance_mm)
            ));
            lines.push(format!(
                "{sub_indent}SEMREF target=EDGE ref={}",
                encode_semref(&c.edge)
            ));
        }
        FeatureKind::CircleSketch(cs) => {
            let plane_hdr = encode_plane_hdr(&cs.plane);
            let rdim = encode_opt_ident(&cs.radius_dim_name);
            lines.push(format!(
                "{indent}FEATURE id={} kind=CIRCLE_SKETCH {plane_hdr} center_u={} center_v={} radius_mm={} radius_dim={rdim}",
                node.id.0,
                fmt_f64(cs.center_u_mm),
                fmt_f64(cs.center_v_mm),
                fmt_f64(cs.radius_mm)
            ));
            if let SketchPlane::OnParentFace { face, .. } = &cs.plane {
                lines.push(format!(
                    "{sub_indent}SEMREF target=PLANE ref={}",
                    encode_semref(face)
                ));
            }
        }
        FeatureKind::ProfileSketch(ps) => {
            let plane_hdr = encode_plane_hdr(&ps.plane);
            lines.push(format!(
                "{indent}FEATURE id={} kind=PROFILE_SKETCH {plane_hdr} outer_segs={} hole_loops={}",
                node.id.0,
                ps.outer.len(),
                ps.holes.len()
            ));
            if let SketchPlane::OnParentFace { face, .. } = &ps.plane {
                lines.push(format!(
                    "{sub_indent}SEMREF target=PLANE ref={}",
                    encode_semref(face)
                ));
            }
            for seg in &ps.outer {
                lines.push(encode_profile_seg(&sub_indent, seg));
            }
            for (h_idx, hole) in ps.holes.iter().enumerate() {
                lines.push(format!(
                    "{sub_indent}HOLE_LOOP idx={h_idx} segs={}",
                    hole.len()
                ));
                let hole_indent = format!("{sub_indent}  ");
                for seg in hole {
                    lines.push(encode_profile_seg(&hole_indent, seg));
                }
            }
        }
        FeatureKind::ExtrudeCut(ec) => {
            let ddim = encode_opt_ident(&ec.depth_dim_name);
            let through = if ec.through_all { 1 } else { 0 };
            lines.push(format!(
                "{indent}FEATURE id={} kind=EXTRUDE_CUT sketch={} target_solid={} depth_mm={} direction_sign={} through_all={through} depth_dim={ddim}",
                node.id.0,
                ec.sketch.0,
                ec.target_solid.0,
                fmt_f64(ec.depth_mm),
                ec.direction_sign
            ));
        }
        FeatureKind::Boolean(b) => {
            let op_str = match b.op {
                BooleanOpKind::Fuse => "FUSE",
                BooleanOpKind::Cut => "CUT",
                BooleanOpKind::Common => "COMMON",
            };
            lines.push(format!(
                "{indent}FEATURE id={} kind=BOOLEAN op={op_str} target_solid={} tool_solid={}",
                node.id.0, b.target_solid.0, b.tool_solid.0
            ));
        }
        FeatureKind::Hole(h) => {
            let plane_hdr = encode_plane_hdr(&h.plane);
            let rdim = encode_opt_ident(&h.radius_dim_name);
            let ddim = encode_opt_ident(&h.depth_dim_name);
            let through = if h.through_all { 1 } else { 0 };
            lines.push(format!(
                "{indent}FEATURE id={} kind=HOLE target_solid={} {plane_hdr} centers={} radius_mm={} depth_mm={} direction_sign={} through_all={through} radius_dim={rdim} depth_dim={ddim}",
                node.id.0,
                h.target_solid.0,
                h.centers_uv.len(),
                fmt_f64(h.radius_mm),
                fmt_f64(h.depth_mm),
                h.direction_sign
            ));
            if let SketchPlane::OnParentFace { face, .. } = &h.plane {
                lines.push(format!(
                    "{sub_indent}SEMREF target=PLANE ref={}",
                    encode_semref(face)
                ));
            }
            for c in &h.centers_uv {
                lines.push(format!(
                    "{sub_indent}HOLE_CENTER u={} v={}",
                    fmt_f64(c[0]),
                    fmt_f64(c[1])
                ));
            }
        }
        FeatureKind::FilletSet(fs) => {
            let rdim = encode_opt_ident(&fs.radius_dim_name);
            let sel = match &fs.selector {
                EdgeSelector::AllEdges => "selector=ALL".to_string(),
                EdgeSelector::CircularJunction {
                    cylinder_feature,
                    end,
                } => {
                    let end_str = match end {
                        CylinderEnd::Start => "START",
                        CylinderEnd::End => "END",
                    };
                    format!(
                        "selector=CIRCULAR_JUNCTION cylinder_feature={} end={end_str}",
                        cylinder_feature.0
                    )
                }
                EdgeSelector::PrismSideEdges { prism_feature } => {
                    format!(
                        "selector=PRISM_SIDE_EDGES prism_feature={}",
                        prism_feature.0
                    )
                }
                EdgeSelector::NearPoint { point_mm, tol_mm } => format!(
                    "selector=NEAR_POINT px={} py={} pz={} tol_mm={}",
                    fmt_f64(point_mm[0]),
                    fmt_f64(point_mm[1]),
                    fmt_f64(point_mm[2]),
                    fmt_f64(*tol_mm)
                ),
            };
            lines.push(format!(
                "{indent}FEATURE id={} kind=FILLET_SET target_solid={} {sel} radius_mm={} radius_dim={rdim}",
                node.id.0,
                fs.target_solid.0,
                fmt_f64(fs.radius_mm)
            ));
        }
    }
    Ok(())
}

fn encode_gcon(indent: &str, c: &GeometricConstraint) -> String {
    match c {
        GeometricConstraint::Fix { point, x, y } => format!(
            "{indent}GCON kind=FIX point={point} x={} y={}",
            fmt_f64(*x),
            fmt_f64(*y)
        ),
        GeometricConstraint::Coincident { p1, p2 } => {
            format!("{indent}GCON kind=COINCIDENT p1={p1} p2={p2}")
        }
        GeometricConstraint::Horizontal { segment } => {
            format!("{indent}GCON kind=HORIZONTAL seg={segment}")
        }
        GeometricConstraint::Vertical { segment } => {
            format!("{indent}GCON kind=VERTICAL seg={segment}")
        }
        GeometricConstraint::Parallel {
            segment_a,
            segment_b,
        } => format!("{indent}GCON kind=PARALLEL seg_a={segment_a} seg_b={segment_b}"),
        GeometricConstraint::Perpendicular {
            segment_a,
            segment_b,
        } => format!("{indent}GCON kind=PERPENDICULAR seg_a={segment_a} seg_b={segment_b}"),
        GeometricConstraint::Distance {
            p1,
            p2,
            value_mm,
            dim_name,
        } => format!(
            "{indent}GCON kind=DIST p1={p1} p2={p2} value_mm={} dim={}",
            fmt_f64(*value_mm),
            encode_opt_ident(dim_name)
        ),
    }
}

fn parse_gcon_record(
    lines: &[&str],
    pos: &mut usize,
) -> Result<GeometricConstraint, ParametricError> {
    let idx = *pos;
    if idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            "unexpected EOF expecting GCON",
        ));
    }
    let line_num = idx + 1;
    let kv = parse_record_kv(lines[idx], "GCON", line_num)?;
    *pos += 1;
    let u32_field =
        |key: &str| parse_strict_u32(req_field(&kv, key, line_num)?, &format!("GCON.{key}"));
    let f64_field =
        |key: &str| parse_strict_f64(req_field(&kv, key, line_num)?, &format!("GCON.{key}"));
    let (constraint, allowed): (GeometricConstraint, &[&str]) =
        match req_field(&kv, "kind", line_num)? {
            "FIX" => (
                GeometricConstraint::Fix {
                    point: u32_field("point")?,
                    x: f64_field("x")?,
                    y: f64_field("y")?,
                },
                &["kind", "point", "x", "y"],
            ),
            "COINCIDENT" => (
                GeometricConstraint::Coincident {
                    p1: u32_field("p1")?,
                    p2: u32_field("p2")?,
                },
                &["kind", "p1", "p2"],
            ),
            "HORIZONTAL" => (
                GeometricConstraint::Horizontal {
                    segment: u32_field("seg")?,
                },
                &["kind", "seg"],
            ),
            "VERTICAL" => (
                GeometricConstraint::Vertical {
                    segment: u32_field("seg")?,
                },
                &["kind", "seg"],
            ),
            "PARALLEL" => (
                GeometricConstraint::Parallel {
                    segment_a: u32_field("seg_a")?,
                    segment_b: u32_field("seg_b")?,
                },
                &["kind", "seg_a", "seg_b"],
            ),
            "PERPENDICULAR" => (
                GeometricConstraint::Perpendicular {
                    segment_a: u32_field("seg_a")?,
                    segment_b: u32_field("seg_b")?,
                },
                &["kind", "seg_a", "seg_b"],
            ),
            "DIST" => (
                GeometricConstraint::Distance {
                    p1: u32_field("p1")?,
                    p2: u32_field("p2")?,
                    value_mm: f64_field("value_mm")?,
                    dim_name: parse_opt_ident(
                        req_field(&kv, "dim", line_num)?,
                        "GCON.dim",
                        line_num,
                    )?,
                },
                &["kind", "p1", "p2", "value_mm", "dim"],
            ),
            other => {
                return Err(ParametricError::unsupported_format(format!(
                    "line {line_num}: unknown GCON kind `{other}`"
                )));
            }
        };
    ensure_no_extra_fields(&kv, allowed, "GCON", line_num)?;
    Ok(constraint)
}

fn encode_plane_hdr(plane: &SketchPlane) -> String {
    match plane {
        SketchPlane::XY => "plane=XY".to_string(),
        SketchPlane::XZ => "plane=XZ".to_string(),
        SketchPlane::YZ => "plane=YZ".to_string(),
        SketchPlane::OnParentFace { parent, .. } => format!("plane=ON_FACE parent={}", parent.0),
    }
}

fn encode_opt_ident(opt: &Option<String>) -> String {
    match opt {
        Some(n) => format!("\"{n}\""),
        None => "NONE".to_string(),
    }
}

fn encode_profile_seg(indent: &str, seg: &ProfileSegment2D) -> String {
    match seg {
        ProfileSegment2D::Line { start, end } => format!(
            "{indent}PSEG kind=LINE x0={} y0={} x1={} y1={}",
            fmt_f64(start[0]),
            fmt_f64(start[1]),
            fmt_f64(end[0]),
            fmt_f64(end[1])
        ),
        ProfileSegment2D::Arc3Pt { start, mid, end } => format!(
            "{indent}PSEG kind=ARC3PT x0={} y0={} xm={} ym={} x1={} y1={}",
            fmt_f64(start[0]),
            fmt_f64(start[1]),
            fmt_f64(mid[0]),
            fmt_f64(mid[1]),
            fmt_f64(end[0]),
            fmt_f64(end[1])
        ),
        ProfileSegment2D::Circle { center, radius_mm } => format!(
            "{indent}PSEG kind=CIRCLE cx={} cy={} r={}",
            fmt_f64(center[0]),
            fmt_f64(center[1]),
            fmt_f64(*radius_mm)
        ),
    }
}

fn encode_history_entry(
    idx: usize,
    cmd: &Command,
    config: &ParametricConfig,
    lines: &mut Vec<String>,
) -> Result<(), ParametricError> {
    match cmd {
        Command::SetSuppressed {
            feature_id,
            suppressed,
        } => {
            let op = if *suppressed { "SUPPRESS" } else { "RESTORE" };
            lines.push(format!(
                "HISTORY_ENTRY idx={idx} op={op} feature_id={}",
                feature_id.0
            ));
        }
        Command::AddFeature(node) => {
            lines.push(format!("HISTORY_ENTRY idx={idx} op=ADD_FEATURE"));
            encode_feature_node(node, "  ", config, lines)?;
        }
        Command::EditDimension {
            feature_id,
            dim_name,
            old_value_mm,
            new_value_mm,
        } => {
            lines.push(format!(
                "HISTORY_ENTRY idx={idx} op=EDIT_DIM feature_id={} dim_name=\"{dim_name}\" old_value_mm={} new_value_mm={}",
                feature_id.0,
                fmt_f64(*old_value_mm),
                fmt_f64(*new_value_mm)
            ));
        }
        Command::EditFeatureParam {
            feature_id,
            param_name,
            old_value_mm,
            new_value_mm,
        } => {
            lines.push(format!(
                "HISTORY_ENTRY idx={idx} op=EDIT_PARAM feature_id={} param_name=\"{param_name}\" old_value_mm={} new_value_mm={}",
                feature_id.0,
                fmt_f64(*old_value_mm),
                fmt_f64(*new_value_mm)
            ));
        }
        Command::AddSketchConstraint {
            feature_id,
            constraint,
        } => {
            lines.push(format!(
                "HISTORY_ENTRY idx={idx} op=ADD_SKETCH_CONSTRAINT feature_id={}",
                feature_id.0
            ));
            lines.push(encode_gcon("  ", constraint));
        }
        Command::Group { label, commands } => {
            lines.push(format!(
                "HISTORY_ENTRY idx={idx} op=GROUP label=\"{label}\" count={}",
                commands.len()
            ));
            for (sub_idx, sub) in commands.iter().enumerate() {
                match sub {
                    Command::SetSuppressed {
                        feature_id,
                        suppressed,
                    } => {
                        let op = if *suppressed { "SUPPRESS" } else { "RESTORE" };
                        lines.push(format!(
                            "  GROUP_SUB idx={sub_idx} op={op} feature_id={}",
                            feature_id.0
                        ));
                    }
                    Command::AddFeature(node) => {
                        lines.push(format!("  GROUP_SUB idx={sub_idx} op=ADD_FEATURE"));
                        encode_feature_node(node, "    ", config, lines)?;
                    }
                    Command::EditDimension {
                        feature_id,
                        dim_name,
                        old_value_mm,
                        new_value_mm,
                    } => {
                        lines.push(format!(
                            "  GROUP_SUB idx={sub_idx} op=EDIT_DIM feature_id={} dim_name=\"{dim_name}\" old_value_mm={} new_value_mm={}",
                            feature_id.0,
                            fmt_f64(*old_value_mm),
                            fmt_f64(*new_value_mm)
                        ));
                    }
                    Command::EditFeatureParam {
                        feature_id,
                        param_name,
                        old_value_mm,
                        new_value_mm,
                    } => {
                        lines.push(format!(
                            "  GROUP_SUB idx={sub_idx} op=EDIT_PARAM feature_id={} param_name=\"{param_name}\" old_value_mm={} new_value_mm={}",
                            feature_id.0,
                            fmt_f64(*old_value_mm),
                            fmt_f64(*new_value_mm)
                        ));
                    }
                    Command::AddSketchConstraint {
                        feature_id,
                        constraint,
                    } => {
                        lines.push(format!(
                            "  GROUP_SUB idx={sub_idx} op=ADD_SKETCH_CONSTRAINT feature_id={}",
                            feature_id.0
                        ));
                        lines.push(encode_gcon("    ", constraint));
                    }
                    Command::Group { .. } => {
                        return Err(ParametricError::history(
                            "nested Group commands are forbidden",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn parse_feature_node(
    lines: &[&str],
    pos: &mut usize,
    config: &ParametricConfig,
) -> Result<FeatureNode, ParametricError> {
    let line_idx = *pos;
    if line_idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            "unexpected EOF expecting FEATURE record",
        ));
    }
    let line_num = line_idx + 1;
    let kv = parse_record_kv(lines[line_idx], "FEATURE", line_num)?;
    *pos += 1;

    let id = FeatureId(parse_strict_u64(
        req_field(&kv, "id", line_num)?,
        "FEATURE.id",
    )?);
    let kind_str = req_field(&kv, "kind", line_num)?;

    let kind = match kind_str {
        "SKETCH" => {
            let plane_str = req_field(&kv, "plane", line_num)?;
            let n_pts = parse_strict_usize(req_field(&kv, "points", line_num)?, "FEATURE.points")?;
            let n_segs = parse_strict_usize(req_field(&kv, "segs", line_num)?, "FEATURE.segs")?;
            let n_cons = parse_strict_usize(
                req_field(&kv, "constraints", line_num)?,
                "FEATURE.constraints",
            )?;
            let total_entities = n_pts.saturating_add(n_segs).saturating_add(n_cons);
            if total_entities > config.max_sketch_entities {
                return Err(ParametricError::resource_limit(format!(
                    "sketch entity count {total_entities} exceeds max_sketch_entities={}",
                    config.max_sketch_entities
                )));
            }

            let plane = match plane_str {
                "XY" => {
                    ensure_no_extra_fields(
                        &kv,
                        &["id", "kind", "plane", "points", "segs", "constraints"],
                        "FEATURE",
                        line_num,
                    )?;
                    SketchPlane::XY
                }
                "XZ" => {
                    ensure_no_extra_fields(
                        &kv,
                        &["id", "kind", "plane", "points", "segs", "constraints"],
                        "FEATURE",
                        line_num,
                    )?;
                    SketchPlane::XZ
                }
                "YZ" => {
                    ensure_no_extra_fields(
                        &kv,
                        &["id", "kind", "plane", "points", "segs", "constraints"],
                        "FEATURE",
                        line_num,
                    )?;
                    SketchPlane::YZ
                }
                "ON_FACE" => {
                    let parent = FeatureId(parse_strict_u64(
                        req_field(&kv, "parent", line_num)?,
                        "FEATURE.parent",
                    )?);
                    ensure_no_extra_fields(
                        &kv,
                        &[
                            "id",
                            "kind",
                            "plane",
                            "parent",
                            "points",
                            "segs",
                            "constraints",
                        ],
                        "FEATURE",
                        line_num,
                    )?;
                    let face = parse_semref_record(lines, pos, "PLANE")?;
                    SketchPlane::OnParentFace { parent, face }
                }
                other => {
                    return Err(ParametricError::unsupported_format(format!(
                        "line {line_num}: unknown sketch plane `{other}`"
                    )));
                }
            };

            let mut points = Vec::with_capacity(n_pts);
            for _ in 0..n_pts {
                points.push(parse_point_record(lines, pos)?);
            }
            let mut segments = Vec::with_capacity(n_segs);
            for _ in 0..n_segs {
                segments.push(parse_seg_record(lines, pos)?);
            }
            let mut constraints = Vec::with_capacity(n_cons);
            for _ in 0..n_cons {
                constraints.push(parse_constraint_or_dim_record(lines, pos)?);
            }

            FeatureKind::Sketch(SketchSpec {
                plane,
                points,
                segments,
                constraints,
            })
        }
        "CONSTRAINED_SKETCH" => {
            let n_pts = parse_strict_usize(req_field(&kv, "points", line_num)?, "FEATURE.points")?;
            let n_segs = parse_strict_usize(req_field(&kv, "segs", line_num)?, "FEATURE.segs")?;
            let n_cons = parse_strict_usize(
                req_field(&kv, "constraints", line_num)?,
                "FEATURE.constraints",
            )?;
            let total_entities = n_pts.saturating_add(n_segs).saturating_add(n_cons);
            if total_entities > config.max_sketch_entities {
                return Err(ParametricError::resource_limit(format!(
                    "constrained sketch entity count {total_entities} exceeds max_sketch_entities={}",
                    config.max_sketch_entities
                )));
            }
            let plane = parse_plane_fields(
                &kv,
                lines,
                pos,
                line_num,
                &["id", "kind", "plane", "points", "segs", "constraints"],
            )?;
            let mut points = Vec::with_capacity(n_pts);
            for _ in 0..n_pts {
                points.push(parse_point_record(lines, pos)?);
            }
            let mut segments = Vec::with_capacity(n_segs);
            for _ in 0..n_segs {
                segments.push(parse_seg_record(lines, pos)?);
            }
            let mut constraints = Vec::with_capacity(n_cons);
            for _ in 0..n_cons {
                constraints.push(parse_gcon_record(lines, pos)?);
            }
            FeatureKind::ConstrainedSketch(ConstrainedSketchSpec {
                plane,
                points,
                segments,
                constraints,
            })
        }
        "EXTRUDE" => {
            let sketch = FeatureId(parse_strict_u64(
                req_field(&kv, "sketch", line_num)?,
                "EXTRUDE.sketch",
            )?);
            let base_raw = req_field(&kv, "base_solid", line_num)?;
            let base_solid = if base_raw == "NONE" {
                None
            } else {
                Some(FeatureId(parse_strict_u64(base_raw, "EXTRUDE.base_solid")?))
            };
            let height_mm =
                parse_strict_f64(req_field(&kv, "height_mm", line_num)?, "EXTRUDE.height_mm")?;
            let dir_raw = req_field(&kv, "direction_sign", line_num)?;
            let direction_sign = match dir_raw {
                "1" | "+1" => 1_i8,
                "-1" => -1_i8,
                other => {
                    return Err(ParametricError::invalid_input(
                        "EXTRUDE.direction_sign",
                        format!("line {line_num}: invalid direction_sign `{other}`"),
                    ));
                }
            };
            let hdim_raw = req_field(&kv, "height_dim", line_num)?;
            let height_dim_name = if hdim_raw == "NONE" {
                None
            } else {
                let s = unquote_field(hdim_raw, "EXTRUDE.height_dim", line_num)?;
                validate_identifier(&s, "EXTRUDE.height_dim")?;
                Some(s)
            };
            ensure_no_extra_fields(
                &kv,
                &[
                    "id",
                    "kind",
                    "sketch",
                    "base_solid",
                    "height_mm",
                    "direction_sign",
                    "height_dim",
                ],
                "FEATURE",
                line_num,
            )?;

            let attach_face = if base_solid.is_some() {
                Some(parse_semref_record(lines, pos, "ATTACH_FACE")?)
            } else {
                None
            };

            FeatureKind::Extrude(ExtrudeSpec {
                sketch,
                base_solid,
                attach_face,
                height_mm,
                height_dim_name,
                direction_sign,
            })
        }
        "REVOLVE" => {
            let sketch = FeatureId(parse_strict_u64(
                req_field(&kv, "sketch", line_num)?,
                "REVOLVE.sketch",
            )?);
            let ox = parse_strict_f64(req_field(&kv, "axis_ox", line_num)?, "REVOLVE.axis_ox")?;
            let oy = parse_strict_f64(req_field(&kv, "axis_oy", line_num)?, "REVOLVE.axis_oy")?;
            let dx = parse_strict_f64(req_field(&kv, "axis_dx", line_num)?, "REVOLVE.axis_dx")?;
            let dy = parse_strict_f64(req_field(&kv, "axis_dy", line_num)?, "REVOLVE.axis_dy")?;
            let angle_deg =
                parse_strict_f64(req_field(&kv, "angle_deg", line_num)?, "REVOLVE.angle_deg")?;
            ensure_no_extra_fields(
                &kv,
                &[
                    "id",
                    "kind",
                    "sketch",
                    "axis_ox",
                    "axis_oy",
                    "axis_dx",
                    "axis_dy",
                    "angle_deg",
                ],
                "FEATURE",
                line_num,
            )?;
            FeatureKind::Revolve(RevolveSpec {
                sketch,
                axis_origin: [ox, oy],
                axis_dir: [dx, dy],
                angle_deg,
            })
        }
        "FILLET" => {
            let target_solid = FeatureId(parse_strict_u64(
                req_field(&kv, "target_solid", line_num)?,
                "FILLET.target_solid",
            )?);
            let radius_mm =
                parse_strict_f64(req_field(&kv, "radius_mm", line_num)?, "FILLET.radius_mm")?;
            ensure_no_extra_fields(
                &kv,
                &["id", "kind", "target_solid", "radius_mm"],
                "FEATURE",
                line_num,
            )?;
            let edge = parse_semref_record(lines, pos, "EDGE")?;
            FeatureKind::Fillet(FilletSpec {
                target_solid,
                edge,
                radius_mm,
            })
        }
        "CHAMFER" => {
            let target_solid = FeatureId(parse_strict_u64(
                req_field(&kv, "target_solid", line_num)?,
                "CHAMFER.target_solid",
            )?);
            let distance_mm = parse_strict_f64(
                req_field(&kv, "distance_mm", line_num)?,
                "CHAMFER.distance_mm",
            )?;
            ensure_no_extra_fields(
                &kv,
                &["id", "kind", "target_solid", "distance_mm"],
                "FEATURE",
                line_num,
            )?;
            let edge = parse_semref_record(lines, pos, "EDGE")?;
            FeatureKind::Chamfer(ChamferSpec {
                target_solid,
                edge,
                distance_mm,
            })
        }
        "CIRCLE_SKETCH" => {
            let center_u_mm = parse_strict_f64(
                req_field(&kv, "center_u", line_num)?,
                "CIRCLE_SKETCH.center_u",
            )?;
            let center_v_mm = parse_strict_f64(
                req_field(&kv, "center_v", line_num)?,
                "CIRCLE_SKETCH.center_v",
            )?;
            let radius_mm = parse_strict_f64(
                req_field(&kv, "radius_mm", line_num)?,
                "CIRCLE_SKETCH.radius_mm",
            )?;
            let radius_dim_name = parse_opt_ident(
                req_field(&kv, "radius_dim", line_num)?,
                "CIRCLE_SKETCH.radius_dim",
                line_num,
            )?;
            let plane = parse_plane_fields(
                &kv,
                lines,
                pos,
                line_num,
                &[
                    "id",
                    "kind",
                    "plane",
                    "center_u",
                    "center_v",
                    "radius_mm",
                    "radius_dim",
                ],
            )?;
            FeatureKind::CircleSketch(CircleSketchSpec {
                plane,
                center_u_mm,
                center_v_mm,
                radius_mm,
                radius_dim_name,
            })
        }
        "PROFILE_SKETCH" => {
            let n_outer = parse_strict_usize(
                req_field(&kv, "outer_segs", line_num)?,
                "PROFILE_SKETCH.outer_segs",
            )?;
            let n_holes = parse_strict_usize(
                req_field(&kv, "hole_loops", line_num)?,
                "PROFILE_SKETCH.hole_loops",
            )?;
            if n_outer > config.max_sketch_entities || n_holes > config.max_sketch_entities {
                return Err(ParametricError::resource_limit(
                    "PROFILE_SKETCH segment/hole count exceeds max_sketch_entities",
                ));
            }
            let plane = parse_plane_fields(
                &kv,
                lines,
                pos,
                line_num,
                &["id", "kind", "plane", "outer_segs", "hole_loops"],
            )?;
            let mut outer = Vec::with_capacity(n_outer);
            for _ in 0..n_outer {
                outer.push(parse_profile_seg_record(lines, pos)?);
            }
            let mut holes = Vec::with_capacity(n_holes);
            for expected_idx in 0..n_holes {
                let h_line_idx = *pos;
                if h_line_idx >= lines.len() {
                    return Err(ParametricError::invalid_input(
                        "PCAD_V1",
                        "unexpected EOF expecting HOLE_LOOP",
                    ));
                }
                let h_line_num = h_line_idx + 1;
                let h_kv = parse_record_kv(lines[h_line_idx], "HOLE_LOOP", h_line_num)?;
                *pos += 1;
                let idx =
                    parse_strict_usize(req_field(&h_kv, "idx", h_line_num)?, "HOLE_LOOP.idx")?;
                if idx != expected_idx {
                    return Err(ParametricError::invalid_input(
                        "HOLE_LOOP.idx",
                        format!("line {h_line_num}: expected idx={expected_idx}, got {idx}"),
                    ));
                }
                let seg_count =
                    parse_strict_usize(req_field(&h_kv, "segs", h_line_num)?, "HOLE_LOOP.segs")?;
                ensure_no_extra_fields(&h_kv, &["idx", "segs"], "HOLE_LOOP", h_line_num)?;
                if seg_count > config.max_sketch_entities {
                    return Err(ParametricError::resource_limit(
                        "HOLE_LOOP seg count exceeds max_sketch_entities",
                    ));
                }
                let mut loop_segs = Vec::with_capacity(seg_count);
                for _ in 0..seg_count {
                    loop_segs.push(parse_profile_seg_record(lines, pos)?);
                }
                holes.push(loop_segs);
            }
            FeatureKind::ProfileSketch(ProfileSketchSpec {
                plane,
                outer,
                holes,
            })
        }
        "EXTRUDE_CUT" => {
            let sketch = FeatureId(parse_strict_u64(
                req_field(&kv, "sketch", line_num)?,
                "EXTRUDE_CUT.sketch",
            )?);
            let target_solid = FeatureId(parse_strict_u64(
                req_field(&kv, "target_solid", line_num)?,
                "EXTRUDE_CUT.target_solid",
            )?);
            let depth_mm = parse_strict_f64(
                req_field(&kv, "depth_mm", line_num)?,
                "EXTRUDE_CUT.depth_mm",
            )?;
            let direction_sign = parse_dir_sign(
                req_field(&kv, "direction_sign", line_num)?,
                "EXTRUDE_CUT.direction_sign",
                line_num,
            )?;
            let through_all = parse_bool_01(
                req_field(&kv, "through_all", line_num)?,
                "EXTRUDE_CUT.through_all",
                line_num,
            )?;
            let depth_dim_name = parse_opt_ident(
                req_field(&kv, "depth_dim", line_num)?,
                "EXTRUDE_CUT.depth_dim",
                line_num,
            )?;
            ensure_no_extra_fields(
                &kv,
                &[
                    "id",
                    "kind",
                    "sketch",
                    "target_solid",
                    "depth_mm",
                    "direction_sign",
                    "through_all",
                    "depth_dim",
                ],
                "FEATURE",
                line_num,
            )?;
            FeatureKind::ExtrudeCut(ExtrudeCutSpec {
                sketch,
                target_solid,
                depth_mm,
                depth_dim_name,
                direction_sign,
                through_all,
            })
        }
        "BOOLEAN" => {
            let op = match req_field(&kv, "op", line_num)? {
                "FUSE" => BooleanOpKind::Fuse,
                "CUT" => BooleanOpKind::Cut,
                "COMMON" => BooleanOpKind::Common,
                other => {
                    return Err(ParametricError::unsupported_format(format!(
                        "line {line_num}: unknown boolean op `{other}`"
                    )));
                }
            };
            let target_solid = FeatureId(parse_strict_u64(
                req_field(&kv, "target_solid", line_num)?,
                "BOOLEAN.target_solid",
            )?);
            let tool_solid = FeatureId(parse_strict_u64(
                req_field(&kv, "tool_solid", line_num)?,
                "BOOLEAN.tool_solid",
            )?);
            ensure_no_extra_fields(
                &kv,
                &["id", "kind", "op", "target_solid", "tool_solid"],
                "FEATURE",
                line_num,
            )?;
            FeatureKind::Boolean(BooleanSpec {
                op,
                target_solid,
                tool_solid,
            })
        }
        "HOLE" => {
            let target_solid = FeatureId(parse_strict_u64(
                req_field(&kv, "target_solid", line_num)?,
                "HOLE.target_solid",
            )?);
            let n_centers =
                parse_strict_usize(req_field(&kv, "centers", line_num)?, "HOLE.centers")?;
            if n_centers > config.max_sketch_entities {
                return Err(ParametricError::resource_limit(format!(
                    "HOLE center count {n_centers} exceeds max_sketch_entities={}",
                    config.max_sketch_entities
                )));
            }
            let radius_mm =
                parse_strict_f64(req_field(&kv, "radius_mm", line_num)?, "HOLE.radius_mm")?;
            let depth_mm =
                parse_strict_f64(req_field(&kv, "depth_mm", line_num)?, "HOLE.depth_mm")?;
            let direction_sign = parse_dir_sign(
                req_field(&kv, "direction_sign", line_num)?,
                "HOLE.direction_sign",
                line_num,
            )?;
            let through_all = parse_bool_01(
                req_field(&kv, "through_all", line_num)?,
                "HOLE.through_all",
                line_num,
            )?;
            let radius_dim_name = parse_opt_ident(
                req_field(&kv, "radius_dim", line_num)?,
                "HOLE.radius_dim",
                line_num,
            )?;
            let depth_dim_name = parse_opt_ident(
                req_field(&kv, "depth_dim", line_num)?,
                "HOLE.depth_dim",
                line_num,
            )?;
            let plane = parse_plane_fields(
                &kv,
                lines,
                pos,
                line_num,
                &[
                    "id",
                    "kind",
                    "target_solid",
                    "plane",
                    "centers",
                    "radius_mm",
                    "depth_mm",
                    "direction_sign",
                    "through_all",
                    "radius_dim",
                    "depth_dim",
                ],
            )?;
            let mut centers_uv = Vec::with_capacity(n_centers);
            for _ in 0..n_centers {
                let c_idx = *pos;
                if c_idx >= lines.len() {
                    return Err(ParametricError::invalid_input(
                        "PCAD_V1",
                        "unexpected EOF expecting HOLE_CENTER",
                    ));
                }
                let c_line_num = c_idx + 1;
                let c_kv = parse_record_kv(lines[c_idx], "HOLE_CENTER", c_line_num)?;
                *pos += 1;
                let u = parse_strict_f64(req_field(&c_kv, "u", c_line_num)?, "HOLE_CENTER.u")?;
                let v = parse_strict_f64(req_field(&c_kv, "v", c_line_num)?, "HOLE_CENTER.v")?;
                ensure_no_extra_fields(&c_kv, &["u", "v"], "HOLE_CENTER", c_line_num)?;
                centers_uv.push([u, v]);
            }
            FeatureKind::Hole(HoleSpec {
                target_solid,
                plane,
                centers_uv,
                radius_mm,
                radius_dim_name,
                depth_mm,
                depth_dim_name,
                direction_sign,
                through_all,
            })
        }
        "FILLET_SET" => {
            let target_solid = FeatureId(parse_strict_u64(
                req_field(&kv, "target_solid", line_num)?,
                "FILLET_SET.target_solid",
            )?);
            let radius_mm = parse_strict_f64(
                req_field(&kv, "radius_mm", line_num)?,
                "FILLET_SET.radius_mm",
            )?;
            let radius_dim_name = parse_opt_ident(
                req_field(&kv, "radius_dim", line_num)?,
                "FILLET_SET.radius_dim",
                line_num,
            )?;
            let selector = match req_field(&kv, "selector", line_num)? {
                "ALL" => {
                    ensure_no_extra_fields(
                        &kv,
                        &[
                            "id",
                            "kind",
                            "target_solid",
                            "selector",
                            "radius_mm",
                            "radius_dim",
                        ],
                        "FEATURE",
                        line_num,
                    )?;
                    EdgeSelector::AllEdges
                }
                "CIRCULAR_JUNCTION" => {
                    let cylinder_feature = FeatureId(parse_strict_u64(
                        req_field(&kv, "cylinder_feature", line_num)?,
                        "FILLET_SET.cylinder_feature",
                    )?);
                    let end = match req_field(&kv, "end", line_num)? {
                        "START" => CylinderEnd::Start,
                        "END" => CylinderEnd::End,
                        other => {
                            return Err(ParametricError::unsupported_format(format!(
                                "line {line_num}: unknown cylinder end `{other}`"
                            )));
                        }
                    };
                    ensure_no_extra_fields(
                        &kv,
                        &[
                            "id",
                            "kind",
                            "target_solid",
                            "selector",
                            "cylinder_feature",
                            "end",
                            "radius_mm",
                            "radius_dim",
                        ],
                        "FEATURE",
                        line_num,
                    )?;
                    EdgeSelector::CircularJunction {
                        cylinder_feature,
                        end,
                    }
                }
                "PRISM_SIDE_EDGES" => {
                    let prism_feature = FeatureId(parse_strict_u64(
                        req_field(&kv, "prism_feature", line_num)?,
                        "FILLET_SET.prism_feature",
                    )?);
                    ensure_no_extra_fields(
                        &kv,
                        &[
                            "id",
                            "kind",
                            "target_solid",
                            "selector",
                            "prism_feature",
                            "radius_mm",
                            "radius_dim",
                        ],
                        "FEATURE",
                        line_num,
                    )?;
                    EdgeSelector::PrismSideEdges { prism_feature }
                }
                "NEAR_POINT" => {
                    let px = parse_strict_f64(req_field(&kv, "px", line_num)?, "FILLET_SET.px")?;
                    let py = parse_strict_f64(req_field(&kv, "py", line_num)?, "FILLET_SET.py")?;
                    let pz = parse_strict_f64(req_field(&kv, "pz", line_num)?, "FILLET_SET.pz")?;
                    let tol_mm =
                        parse_strict_f64(req_field(&kv, "tol_mm", line_num)?, "FILLET_SET.tol_mm")?;
                    ensure_no_extra_fields(
                        &kv,
                        &[
                            "id",
                            "kind",
                            "target_solid",
                            "selector",
                            "px",
                            "py",
                            "pz",
                            "tol_mm",
                            "radius_mm",
                            "radius_dim",
                        ],
                        "FEATURE",
                        line_num,
                    )?;
                    EdgeSelector::NearPoint {
                        point_mm: [px, py, pz],
                        tol_mm,
                    }
                }
                other => {
                    return Err(ParametricError::unsupported_format(format!(
                        "line {line_num}: unknown FILLET_SET selector `{other}`"
                    )));
                }
            };
            FeatureKind::FilletSet(FilletSetSpec {
                target_solid,
                selector,
                radius_mm,
                radius_dim_name,
            })
        }
        other => {
            return Err(ParametricError::unsupported_format(format!(
                "line {line_num}: unknown feature kind `{other}`"
            )));
        }
    };

    let node = FeatureNode { id, kind };
    node.validate(config)?;
    Ok(node)
}

fn parse_plane_fields(
    kv: &BTreeMap<&str, &str>,
    lines: &[&str],
    pos: &mut usize,
    line_num: usize,
    base_allowed: &[&str],
) -> Result<SketchPlane, ParametricError> {
    match req_field(kv, "plane", line_num)? {
        "XY" => {
            ensure_no_extra_fields(kv, base_allowed, "FEATURE", line_num)?;
            Ok(SketchPlane::XY)
        }
        "XZ" => {
            ensure_no_extra_fields(kv, base_allowed, "FEATURE", line_num)?;
            Ok(SketchPlane::XZ)
        }
        "YZ" => {
            ensure_no_extra_fields(kv, base_allowed, "FEATURE", line_num)?;
            Ok(SketchPlane::YZ)
        }
        "ON_FACE" => {
            let parent = FeatureId(parse_strict_u64(
                req_field(kv, "parent", line_num)?,
                "FEATURE.parent",
            )?);
            let mut allowed = base_allowed.to_vec();
            allowed.push("parent");
            ensure_no_extra_fields(kv, &allowed, "FEATURE", line_num)?;
            let face = parse_semref_record(lines, pos, "PLANE")?;
            Ok(SketchPlane::OnParentFace { parent, face })
        }
        other => Err(ParametricError::unsupported_format(format!(
            "line {line_num}: unknown sketch plane `{other}`"
        ))),
    }
}

fn parse_opt_ident(
    raw: &str,
    field: &str,
    line_num: usize,
) -> Result<Option<String>, ParametricError> {
    if raw == "NONE" {
        Ok(None)
    } else {
        let s = unquote_field(raw, field, line_num)?;
        validate_identifier(&s, field)?;
        Ok(Some(s))
    }
}

fn parse_dir_sign(raw: &str, field: &str, line_num: usize) -> Result<i8, ParametricError> {
    match raw {
        "1" | "+1" => Ok(1_i8),
        "-1" => Ok(-1_i8),
        other => Err(ParametricError::invalid_input(
            field,
            format!("line {line_num}: invalid direction_sign `{other}`"),
        )),
    }
}

fn parse_bool_01(raw: &str, field: &str, line_num: usize) -> Result<bool, ParametricError> {
    match raw {
        "0" => Ok(false),
        "1" => Ok(true),
        other => Err(ParametricError::invalid_input(
            field,
            format!("line {line_num}: expected 0 or 1, got `{other}`"),
        )),
    }
}

fn parse_profile_seg_record(
    lines: &[&str],
    pos: &mut usize,
) -> Result<ProfileSegment2D, ParametricError> {
    let idx = *pos;
    if idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            "unexpected EOF expecting PSEG",
        ));
    }
    let line_num = idx + 1;
    let kv = parse_record_kv(lines[idx], "PSEG", line_num)?;
    *pos += 1;
    match req_field(&kv, "kind", line_num)? {
        "LINE" => {
            let x0 = parse_strict_f64(req_field(&kv, "x0", line_num)?, "PSEG.x0")?;
            let y0 = parse_strict_f64(req_field(&kv, "y0", line_num)?, "PSEG.y0")?;
            let x1 = parse_strict_f64(req_field(&kv, "x1", line_num)?, "PSEG.x1")?;
            let y1 = parse_strict_f64(req_field(&kv, "y1", line_num)?, "PSEG.y1")?;
            ensure_no_extra_fields(&kv, &["kind", "x0", "y0", "x1", "y1"], "PSEG", line_num)?;
            Ok(ProfileSegment2D::Line {
                start: [x0, y0],
                end: [x1, y1],
            })
        }
        "ARC3PT" => {
            let x0 = parse_strict_f64(req_field(&kv, "x0", line_num)?, "PSEG.x0")?;
            let y0 = parse_strict_f64(req_field(&kv, "y0", line_num)?, "PSEG.y0")?;
            let xm = parse_strict_f64(req_field(&kv, "xm", line_num)?, "PSEG.xm")?;
            let ym = parse_strict_f64(req_field(&kv, "ym", line_num)?, "PSEG.ym")?;
            let x1 = parse_strict_f64(req_field(&kv, "x1", line_num)?, "PSEG.x1")?;
            let y1 = parse_strict_f64(req_field(&kv, "y1", line_num)?, "PSEG.y1")?;
            ensure_no_extra_fields(
                &kv,
                &["kind", "x0", "y0", "xm", "ym", "x1", "y1"],
                "PSEG",
                line_num,
            )?;
            Ok(ProfileSegment2D::Arc3Pt {
                start: [x0, y0],
                mid: [xm, ym],
                end: [x1, y1],
            })
        }
        "CIRCLE" => {
            let cx = parse_strict_f64(req_field(&kv, "cx", line_num)?, "PSEG.cx")?;
            let cy = parse_strict_f64(req_field(&kv, "cy", line_num)?, "PSEG.cy")?;
            let r = parse_strict_f64(req_field(&kv, "r", line_num)?, "PSEG.r")?;
            ensure_no_extra_fields(&kv, &["kind", "cx", "cy", "r"], "PSEG", line_num)?;
            Ok(ProfileSegment2D::Circle {
                center: [cx, cy],
                radius_mm: r,
            })
        }
        other => Err(ParametricError::unsupported_format(format!(
            "line {line_num}: unknown PSEG kind `{other}`"
        ))),
    }
}

fn parse_semref_record(
    lines: &[&str],
    pos: &mut usize,
    expected_target: &str,
) -> Result<SemanticRef, ParametricError> {
    let idx = *pos;
    if idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            format!("unexpected EOF expecting SEMREF target={expected_target}"),
        ));
    }
    let line_num = idx + 1;
    let kv = parse_record_kv(lines[idx], "SEMREF", line_num)?;
    *pos += 1;
    let target = req_field(&kv, "target", line_num)?;
    if target != expected_target {
        return Err(ParametricError::invalid_input(
            "SEMREF.target",
            format!("line {line_num}: expected target={expected_target}, got `{target}`"),
        ));
    }
    let raw_ref = req_field(&kv, "ref", line_num)?;
    ensure_no_extra_fields(&kv, &["target", "ref"], "SEMREF", line_num)?;
    decode_semref(raw_ref, 0)
}

fn parse_point_record(lines: &[&str], pos: &mut usize) -> Result<SketchPoint, ParametricError> {
    let idx = *pos;
    if idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            "unexpected EOF expecting POINT",
        ));
    }
    let line_num = idx + 1;
    let kv = parse_record_kv(lines[idx], "POINT", line_num)?;
    *pos += 1;
    let id = parse_strict_u32(req_field(&kv, "id", line_num)?, "POINT.id")?;
    let x = parse_strict_f64(req_field(&kv, "x", line_num)?, "POINT.x")?;
    let y = parse_strict_f64(req_field(&kv, "y", line_num)?, "POINT.y")?;
    ensure_no_extra_fields(&kv, &["id", "x", "y"], "POINT", line_num)?;
    Ok(SketchPoint { id, x, y })
}

fn parse_seg_record(lines: &[&str], pos: &mut usize) -> Result<SketchSegment, ParametricError> {
    let idx = *pos;
    if idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            "unexpected EOF expecting SEG",
        ));
    }
    let line_num = idx + 1;
    let kv = parse_record_kv(lines[idx], "SEG", line_num)?;
    *pos += 1;
    let id = parse_strict_u32(req_field(&kv, "id", line_num)?, "SEG.id")?;
    let start = parse_strict_u32(req_field(&kv, "start", line_num)?, "SEG.start")?;
    let end = parse_strict_u32(req_field(&kv, "end", line_num)?, "SEG.end")?;
    ensure_no_extra_fields(&kv, &["id", "start", "end"], "SEG", line_num)?;
    Ok(SketchSegment { id, start, end })
}

fn parse_constraint_or_dim_record(
    lines: &[&str],
    pos: &mut usize,
) -> Result<SketchConstraint, ParametricError> {
    let idx = *pos;
    if idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            "unexpected EOF expecting CONSTRAINT or DIM",
        ));
    }
    let line_num = idx + 1;
    let trimmed = lines[idx].trim_start();
    *pos += 1;

    if trimmed.starts_with("DIM ") {
        let kv = parse_record_kv(lines[idx], "DIM", line_num)?;
        let name = unquote_field(req_field(&kv, "name", line_num)?, "DIM.name", line_num)?;
        let p1 = parse_strict_u32(req_field(&kv, "p1", line_num)?, "DIM.p1")?;
        let p2 = parse_strict_u32(req_field(&kv, "p2", line_num)?, "DIM.p2")?;
        let axis = match req_field(&kv, "axis", line_num)? {
            "X" => DimensionAxis::X,
            "Y" => DimensionAxis::Y,
            "EUCLIDEAN" => DimensionAxis::Euclidean,
            other => {
                return Err(ParametricError::unsupported_format(format!(
                    "line {line_num}: unknown dimension axis `{other}`"
                )));
            }
        };
        let value_mm = parse_strict_f64(req_field(&kv, "value_mm", line_num)?, "DIM.value_mm")?;
        ensure_no_extra_fields(
            &kv,
            &["name", "p1", "p2", "axis", "value_mm"],
            "DIM",
            line_num,
        )?;
        return Ok(SketchConstraint::NamedDimension {
            name,
            p1,
            p2,
            axis,
            value_mm,
        });
    }

    let kv = parse_record_kv(lines[idx], "CONSTRAINT", line_num)?;
    let kind = req_field(&kv, "kind", line_num)?;
    match kind {
        "FIXED" => {
            let point = parse_strict_u32(req_field(&kv, "point", line_num)?, "CONSTRAINT.point")?;
            let x = parse_strict_f64(req_field(&kv, "x", line_num)?, "CONSTRAINT.x")?;
            let y = parse_strict_f64(req_field(&kv, "y", line_num)?, "CONSTRAINT.y")?;
            ensure_no_extra_fields(&kv, &["kind", "point", "x", "y"], "CONSTRAINT", line_num)?;
            Ok(SketchConstraint::FixedPoint { point, x, y })
        }
        "COINCIDENT" => {
            let p1 = parse_strict_u32(req_field(&kv, "p1", line_num)?, "CONSTRAINT.p1")?;
            let p2 = parse_strict_u32(req_field(&kv, "p2", line_num)?, "CONSTRAINT.p2")?;
            ensure_no_extra_fields(&kv, &["kind", "p1", "p2"], "CONSTRAINT", line_num)?;
            Ok(SketchConstraint::Coincident { p1, p2 })
        }
        "HORIZONTAL" => {
            let p1 = parse_strict_u32(req_field(&kv, "p1", line_num)?, "CONSTRAINT.p1")?;
            let p2 = parse_strict_u32(req_field(&kv, "p2", line_num)?, "CONSTRAINT.p2")?;
            ensure_no_extra_fields(&kv, &["kind", "p1", "p2"], "CONSTRAINT", line_num)?;
            Ok(SketchConstraint::Horizontal { p1, p2 })
        }
        "VERTICAL" => {
            let p1 = parse_strict_u32(req_field(&kv, "p1", line_num)?, "CONSTRAINT.p1")?;
            let p2 = parse_strict_u32(req_field(&kv, "p2", line_num)?, "CONSTRAINT.p2")?;
            ensure_no_extra_fields(&kv, &["kind", "p1", "p2"], "CONSTRAINT", line_num)?;
            Ok(SketchConstraint::Vertical { p1, p2 })
        }
        "DIST_X" => {
            let p1 = parse_strict_u32(req_field(&kv, "p1", line_num)?, "CONSTRAINT.p1")?;
            let p2 = parse_strict_u32(req_field(&kv, "p2", line_num)?, "CONSTRAINT.p2")?;
            let value_mm =
                parse_strict_f64(req_field(&kv, "value_mm", line_num)?, "CONSTRAINT.value_mm")?;
            ensure_no_extra_fields(
                &kv,
                &["kind", "p1", "p2", "value_mm"],
                "CONSTRAINT",
                line_num,
            )?;
            Ok(SketchConstraint::DistanceX { p1, p2, value_mm })
        }
        "DIST_Y" => {
            let p1 = parse_strict_u32(req_field(&kv, "p1", line_num)?, "CONSTRAINT.p1")?;
            let p2 = parse_strict_u32(req_field(&kv, "p2", line_num)?, "CONSTRAINT.p2")?;
            let value_mm =
                parse_strict_f64(req_field(&kv, "value_mm", line_num)?, "CONSTRAINT.value_mm")?;
            ensure_no_extra_fields(
                &kv,
                &["kind", "p1", "p2", "value_mm"],
                "CONSTRAINT",
                line_num,
            )?;
            Ok(SketchConstraint::DistanceY { p1, p2, value_mm })
        }
        "DIST" => {
            let p1 = parse_strict_u32(req_field(&kv, "p1", line_num)?, "CONSTRAINT.p1")?;
            let p2 = parse_strict_u32(req_field(&kv, "p2", line_num)?, "CONSTRAINT.p2")?;
            let value_mm =
                parse_strict_f64(req_field(&kv, "value_mm", line_num)?, "CONSTRAINT.value_mm")?;
            ensure_no_extra_fields(
                &kv,
                &["kind", "p1", "p2", "value_mm"],
                "CONSTRAINT",
                line_num,
            )?;
            Ok(SketchConstraint::Distance { p1, p2, value_mm })
        }
        other => Err(ParametricError::unsupported_format(format!(
            "line {line_num}: unknown constraint kind `{other}`"
        ))),
    }
}

fn parse_history_entry(
    lines: &[&str],
    pos: &mut usize,
    expected_idx: usize,
    config: &ParametricConfig,
) -> Result<Command, ParametricError> {
    let line_idx = *pos;
    if line_idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            format!("unexpected EOF expecting HISTORY_ENTRY idx={expected_idx}"),
        ));
    }
    let line_num = line_idx + 1;
    let kv = parse_record_kv(lines[line_idx], "HISTORY_ENTRY", line_num)?;
    *pos += 1;

    let idx = parse_strict_usize(req_field(&kv, "idx", line_num)?, "HISTORY_ENTRY.idx")?;
    if idx != expected_idx {
        return Err(ParametricError::history(format!(
            "line {line_num}: expected HISTORY_ENTRY idx={expected_idx}, got {idx}"
        )));
    }
    let op = req_field(&kv, "op", line_num)?;
    match op {
        "SUPPRESS" | "RESTORE" => {
            ensure_no_extra_fields(&kv, &["idx", "op", "feature_id"], "HISTORY_ENTRY", line_num)?;
            let id = parse_strict_u64(
                req_field(&kv, "feature_id", line_num)?,
                "HISTORY_ENTRY.feature_id",
            )?;
            Ok(Command::SetSuppressed {
                feature_id: FeatureId(id),
                suppressed: op == "SUPPRESS",
            })
        }
        "ADD_FEATURE" => {
            ensure_no_extra_fields(&kv, &["idx", "op"], "HISTORY_ENTRY", line_num)?;
            let node = parse_feature_node(lines, pos, config)?;
            Ok(Command::AddFeature(node))
        }
        "EDIT_DIM" => {
            let feature_id = FeatureId(parse_strict_u64(
                req_field(&kv, "feature_id", line_num)?,
                "EDIT_DIM.feature_id",
            )?);
            let dim_name = unquote_field(
                req_field(&kv, "dim_name", line_num)?,
                "EDIT_DIM.dim_name",
                line_num,
            )?;
            let old_value_mm = parse_strict_f64(
                req_field(&kv, "old_value_mm", line_num)?,
                "EDIT_DIM.old_value_mm",
            )?;
            let new_value_mm = parse_strict_f64(
                req_field(&kv, "new_value_mm", line_num)?,
                "EDIT_DIM.new_value_mm",
            )?;
            ensure_no_extra_fields(
                &kv,
                &[
                    "idx",
                    "op",
                    "feature_id",
                    "dim_name",
                    "old_value_mm",
                    "new_value_mm",
                ],
                "HISTORY_ENTRY",
                line_num,
            )?;
            Ok(Command::EditDimension {
                feature_id,
                dim_name,
                old_value_mm,
                new_value_mm,
            })
        }
        "EDIT_PARAM" => {
            let feature_id = FeatureId(parse_strict_u64(
                req_field(&kv, "feature_id", line_num)?,
                "EDIT_PARAM.feature_id",
            )?);
            let param_name = unquote_field(
                req_field(&kv, "param_name", line_num)?,
                "EDIT_PARAM.param_name",
                line_num,
            )?;
            let old_value_mm = parse_strict_f64(
                req_field(&kv, "old_value_mm", line_num)?,
                "EDIT_PARAM.old_value_mm",
            )?;
            let new_value_mm = parse_strict_f64(
                req_field(&kv, "new_value_mm", line_num)?,
                "EDIT_PARAM.new_value_mm",
            )?;
            ensure_no_extra_fields(
                &kv,
                &[
                    "idx",
                    "op",
                    "feature_id",
                    "param_name",
                    "old_value_mm",
                    "new_value_mm",
                ],
                "HISTORY_ENTRY",
                line_num,
            )?;
            Ok(Command::EditFeatureParam {
                feature_id,
                param_name,
                old_value_mm,
                new_value_mm,
            })
        }
        "ADD_SKETCH_CONSTRAINT" => {
            ensure_no_extra_fields(&kv, &["idx", "op", "feature_id"], "HISTORY_ENTRY", line_num)?;
            let feature_id = FeatureId(parse_strict_u64(
                req_field(&kv, "feature_id", line_num)?,
                "ADD_SKETCH_CONSTRAINT.feature_id",
            )?);
            let constraint = parse_gcon_record(lines, pos)?;
            Ok(Command::AddSketchConstraint {
                feature_id,
                constraint,
            })
        }
        "GROUP" => {
            let label = unquote_field(req_field(&kv, "label", line_num)?, "GROUP.label", line_num)?;
            let count = parse_strict_usize(req_field(&kv, "count", line_num)?, "GROUP.count")?;
            ensure_no_extra_fields(
                &kv,
                &["idx", "op", "label", "count"],
                "HISTORY_ENTRY",
                line_num,
            )?;
            if count == 0 || count > config.max_features {
                return Err(ParametricError::history(format!(
                    "line {line_num}: GROUP count {count} outside [1, {}]",
                    config.max_features
                )));
            }
            let mut sub_cmds = Vec::with_capacity(count);
            for sub_expected in 0..count {
                sub_cmds.push(parse_group_sub(lines, pos, sub_expected, config)?);
            }
            Ok(Command::Group {
                label,
                commands: sub_cmds,
            })
        }
        other => Err(ParametricError::unsupported_format(format!(
            "line {line_num}: unknown history op `{other}`"
        ))),
    }
}

fn parse_group_sub(
    lines: &[&str],
    pos: &mut usize,
    expected_idx: usize,
    config: &ParametricConfig,
) -> Result<Command, ParametricError> {
    let line_idx = *pos;
    if line_idx >= lines.len() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            format!("unexpected EOF expecting GROUP_SUB idx={expected_idx}"),
        ));
    }
    let line_num = line_idx + 1;
    let kv = parse_record_kv(lines[line_idx], "GROUP_SUB", line_num)?;
    *pos += 1;

    let idx = parse_strict_usize(req_field(&kv, "idx", line_num)?, "GROUP_SUB.idx")?;
    if idx != expected_idx {
        return Err(ParametricError::history(format!(
            "line {line_num}: expected GROUP_SUB idx={expected_idx}, got {idx}"
        )));
    }
    let op = req_field(&kv, "op", line_num)?;
    match op {
        "SUPPRESS" | "RESTORE" => {
            ensure_no_extra_fields(&kv, &["idx", "op", "feature_id"], "GROUP_SUB", line_num)?;
            let id = parse_strict_u64(
                req_field(&kv, "feature_id", line_num)?,
                "GROUP_SUB.feature_id",
            )?;
            Ok(Command::SetSuppressed {
                feature_id: FeatureId(id),
                suppressed: op == "SUPPRESS",
            })
        }
        "ADD_FEATURE" => {
            ensure_no_extra_fields(&kv, &["idx", "op"], "GROUP_SUB", line_num)?;
            let node = parse_feature_node(lines, pos, config)?;
            Ok(Command::AddFeature(node))
        }
        "EDIT_DIM" => {
            let feature_id = FeatureId(parse_strict_u64(
                req_field(&kv, "feature_id", line_num)?,
                "GROUP_SUB.feature_id",
            )?);
            let dim_name = unquote_field(
                req_field(&kv, "dim_name", line_num)?,
                "GROUP_SUB.dim_name",
                line_num,
            )?;
            let old_value_mm = parse_strict_f64(
                req_field(&kv, "old_value_mm", line_num)?,
                "GROUP_SUB.old_value_mm",
            )?;
            let new_value_mm = parse_strict_f64(
                req_field(&kv, "new_value_mm", line_num)?,
                "GROUP_SUB.new_value_mm",
            )?;
            ensure_no_extra_fields(
                &kv,
                &[
                    "idx",
                    "op",
                    "feature_id",
                    "dim_name",
                    "old_value_mm",
                    "new_value_mm",
                ],
                "GROUP_SUB",
                line_num,
            )?;
            Ok(Command::EditDimension {
                feature_id,
                dim_name,
                old_value_mm,
                new_value_mm,
            })
        }
        "EDIT_PARAM" => {
            let feature_id = FeatureId(parse_strict_u64(
                req_field(&kv, "feature_id", line_num)?,
                "GROUP_SUB.feature_id",
            )?);
            let param_name = unquote_field(
                req_field(&kv, "param_name", line_num)?,
                "GROUP_SUB.param_name",
                line_num,
            )?;
            let old_value_mm = parse_strict_f64(
                req_field(&kv, "old_value_mm", line_num)?,
                "GROUP_SUB.old_value_mm",
            )?;
            let new_value_mm = parse_strict_f64(
                req_field(&kv, "new_value_mm", line_num)?,
                "GROUP_SUB.new_value_mm",
            )?;
            ensure_no_extra_fields(
                &kv,
                &[
                    "idx",
                    "op",
                    "feature_id",
                    "param_name",
                    "old_value_mm",
                    "new_value_mm",
                ],
                "GROUP_SUB",
                line_num,
            )?;
            Ok(Command::EditFeatureParam {
                feature_id,
                param_name,
                old_value_mm,
                new_value_mm,
            })
        }
        "ADD_SKETCH_CONSTRAINT" => {
            ensure_no_extra_fields(&kv, &["idx", "op", "feature_id"], "GROUP_SUB", line_num)?;
            let feature_id = FeatureId(parse_strict_u64(
                req_field(&kv, "feature_id", line_num)?,
                "GROUP_SUB.feature_id",
            )?);
            let constraint = parse_gcon_record(lines, pos)?;
            Ok(Command::AddSketchConstraint {
                feature_id,
                constraint,
            })
        }
        other => Err(ParametricError::unsupported_format(format!(
            "line {line_num}: unsupported GROUP_SUB op `{other}`"
        ))),
    }
}

fn encode_role(role: TopoRole) -> String {
    match role {
        TopoRole::CapStart => "CAP_START".to_string(),
        TopoRole::CapEnd => "CAP_END".to_string(),
        TopoRole::SideWall(i) => format!("SIDE_WALL:{i}"),
        TopoRole::RevolveStep(i) => format!("REVOLVE_STEP:{i}"),
        TopoRole::RevolveOuter(i) => format!("REVOLVE_OUTER:{i}"),
        TopoRole::FilletCyl(i) => format!("FILLET_CYL:{i}"),
        TopoRole::ChamferBevel(i) => format!("CHAMFER_BEVEL:{i}"),
        TopoRole::BossWall(i) => format!("BOSS_WALL:{i}"),
        TopoRole::BossTop => "BOSS_TOP".to_string(),
        TopoRole::Imported(i) => format!("IMPORTED:{i}"),
    }
}

fn decode_role(s: &str) -> Result<TopoRole, ParametricError> {
    if s == "CAP_START" {
        return Ok(TopoRole::CapStart);
    }
    if s == "CAP_END" {
        return Ok(TopoRole::CapEnd);
    }
    if s == "BOSS_TOP" {
        return Ok(TopoRole::BossTop);
    }
    if let Some((prefix, idx_str)) = s.split_once(':') {
        let idx = parse_strict_u32(idx_str, "TopoRole.idx")?;
        return match prefix {
            "SIDE_WALL" => Ok(TopoRole::SideWall(idx)),
            "REVOLVE_STEP" => Ok(TopoRole::RevolveStep(idx)),
            "REVOLVE_OUTER" => Ok(TopoRole::RevolveOuter(idx)),
            "FILLET_CYL" => Ok(TopoRole::FilletCyl(idx)),
            "CHAMFER_BEVEL" => Ok(TopoRole::ChamferBevel(idx)),
            "BOSS_WALL" => Ok(TopoRole::BossWall(idx)),
            "IMPORTED" => Ok(TopoRole::Imported(idx)),
            _ => Err(ParametricError::unsupported_format(format!(
                "unknown TopoRole `{s}`"
            ))),
        };
    }
    Err(ParametricError::unsupported_format(format!(
        "unknown TopoRole `{s}`"
    )))
}

fn encode_semref(r: &SemanticRef) -> String {
    match r {
        SemanticRef::EdgeByProvenance {
            owner_feature,
            role,
            local_id,
        } => format!(
            "EDGE(owner={},role={},local={local_id})",
            owner_feature.0,
            encode_role(*role)
        ),
        SemanticRef::FaceByProvenance {
            owner_feature,
            role,
            local_id,
        } => format!(
            "FACE(owner={},role={},local={local_id})",
            owner_feature.0,
            encode_role(*role)
        ),
        SemanticRef::EdgeBySharedFaces {
            face_a,
            face_b,
            tag,
        } => {
            let t = match tag {
                Some(v) => v.to_string(),
                None => "NONE".to_string(),
            };
            format!(
                "SHARED(a={},b={},tag={t})",
                encode_semref(face_a),
                encode_semref(face_b)
            )
        }
    }
}

fn decode_semref(s: &str, depth: usize) -> Result<SemanticRef, ParametricError> {
    if depth > 4 {
        return Err(ParametricError::invalid_input(
            "SemanticRef",
            "nesting depth exceeds 4",
        ));
    }
    if let Some(inner) = s.strip_prefix("EDGE(").and_then(|x| x.strip_suffix(')')) {
        let parts = split_top_level_commas(inner)?;
        if parts.len() != 3 {
            return Err(ParametricError::invalid_input(
                "SemanticRef",
                "invalid EDGE(...)",
            ));
        }
        let owner = FeatureId(parse_strict_u64(
            parts[0]
                .strip_prefix("owner=")
                .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected owner="))?,
            "SemanticRef.owner",
        )?);
        let role = decode_role(
            parts[1]
                .strip_prefix("role=")
                .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected role="))?,
        )?;
        let local_id = parse_strict_u32(
            parts[2]
                .strip_prefix("local=")
                .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected local="))?,
            "SemanticRef.local",
        )?;
        let res = SemanticRef::EdgeByProvenance {
            owner_feature: owner,
            role,
            local_id,
        };
        res.validate(depth)?;
        return Ok(res);
    }
    if let Some(inner) = s.strip_prefix("FACE(").and_then(|x| x.strip_suffix(')')) {
        let parts = split_top_level_commas(inner)?;
        if parts.len() != 3 {
            return Err(ParametricError::invalid_input(
                "SemanticRef",
                "invalid FACE(...)",
            ));
        }
        let owner = FeatureId(parse_strict_u64(
            parts[0]
                .strip_prefix("owner=")
                .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected owner="))?,
            "SemanticRef.owner",
        )?);
        let role = decode_role(
            parts[1]
                .strip_prefix("role=")
                .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected role="))?,
        )?;
        let local_id = parse_strict_u32(
            parts[2]
                .strip_prefix("local=")
                .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected local="))?,
            "SemanticRef.local",
        )?;
        let res = SemanticRef::FaceByProvenance {
            owner_feature: owner,
            role,
            local_id,
        };
        res.validate(depth)?;
        return Ok(res);
    }
    if let Some(inner) = s.strip_prefix("SHARED(").and_then(|x| x.strip_suffix(')')) {
        let parts = split_top_level_commas(inner)?;
        if parts.len() != 3 {
            return Err(ParametricError::invalid_input(
                "SemanticRef",
                "invalid SHARED(...)",
            ));
        }
        let a_str = parts[0]
            .strip_prefix("a=")
            .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected a="))?;
        let b_str = parts[1]
            .strip_prefix("b=")
            .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected b="))?;
        let tag_str = parts[2]
            .strip_prefix("tag=")
            .ok_or_else(|| ParametricError::invalid_input("SemanticRef", "expected tag="))?;
        let face_a = decode_semref(a_str, depth + 1)?;
        let face_b = decode_semref(b_str, depth + 1)?;
        let tag = if tag_str == "NONE" {
            None
        } else {
            Some(parse_strict_u32(tag_str, "SemanticRef.tag")?)
        };
        let res = SemanticRef::EdgeBySharedFaces {
            face_a: Box::new(face_a),
            face_b: Box::new(face_b),
            tag,
        };
        res.validate(depth)?;
        return Ok(res);
    }
    Err(ParametricError::unsupported_format(format!(
        "unknown SemanticRef `{s}`"
    )))
}

fn split_top_level_commas(s: &str) -> Result<Vec<&str>, ParametricError> {
    let mut parts = Vec::new();
    let mut paren_depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => paren_depth += 1,
            ')' => {
                if paren_depth == 0 {
                    return Err(ParametricError::invalid_input(
                        "SemanticRef",
                        "unmatched `)` in SemanticRef",
                    ));
                }
                paren_depth -= 1;
            }
            ',' if paren_depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if paren_depth != 0 {
        return Err(ParametricError::invalid_input(
            "SemanticRef",
            "unclosed `(` in SemanticRef",
        ));
    }
    parts.push(&s[start..]);
    Ok(parts)
}

fn parse_record_kv<'a>(
    line: &'a str,
    expected_tag: &str,
    line_num: usize,
) -> Result<BTreeMap<&'a str, &'a str>, ParametricError> {
    let tokens = tokenize_line(line.trim_start(), line_num)?;
    if tokens.is_empty() {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            format!("line {line_num}: empty record"),
        ));
    }
    if tokens[0] != expected_tag {
        return Err(ParametricError::invalid_input(
            "PCAD_V1",
            format!(
                "line {line_num}: expected record `{expected_tag}`, got `{}`",
                tokens[0]
            ),
        ));
    }
    let mut map = BTreeMap::new();
    for tok in &tokens[1..] {
        let Some((k, v)) = tok.split_once('=') else {
            return Err(ParametricError::invalid_input(
                "PCAD_V1",
                format!("line {line_num}: expected `key=value`, got `{tok}`"),
            ));
        };
        if k.is_empty() || v.is_empty() {
            return Err(ParametricError::invalid_input(
                "PCAD_V1",
                format!("line {line_num}: malformed `key=value` token `{tok}`"),
            ));
        }
        if map.insert(k, v).is_some() {
            return Err(ParametricError::duplicate_id(
                "field",
                format!("line {line_num}: {k}"),
            ));
        }
    }
    Ok(map)
}

fn tokenize_line(s: &str, line_num: usize) -> Result<Vec<&str>, ParametricError> {
    let mut tokens = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let n = bytes.len();

    while i < n {
        while i < n && bytes[i] == b' ' {
            i += 1;
        }
        if i >= n {
            break;
        }
        let start = i;
        let mut in_quotes = false;
        while i < n {
            if bytes[i] == b'"' {
                in_quotes = !in_quotes;
                i += 1;
            } else if bytes[i] == b' ' && !in_quotes {
                break;
            } else if bytes[i] == b'\t' {
                return Err(ParametricError::invalid_input(
                    "PCAD_V1",
                    format!("line {line_num}: tab character disallowed"),
                ));
            } else {
                i += 1;
            }
        }
        if in_quotes {
            return Err(ParametricError::invalid_input(
                "PCAD_V1",
                format!("line {line_num}: unterminated quoted string"),
            ));
        }
        tokens.push(&s[start..i]);
    }
    Ok(tokens)
}

fn req_field<'a>(
    kv: &BTreeMap<&'a str, &'a str>,
    key: &str,
    line_num: usize,
) -> Result<&'a str, ParametricError> {
    kv.get(key).copied().ok_or_else(|| {
        ParametricError::invalid_input(
            "PCAD_V1",
            format!("line {line_num}: missing required field `{key}`"),
        )
    })
}

fn ensure_no_extra_fields(
    kv: &BTreeMap<&str, &str>,
    allowed: &[&str],
    record: &str,
    line_num: usize,
) -> Result<(), ParametricError> {
    for &k in kv.keys() {
        if !allowed.contains(&k) {
            return Err(ParametricError::invalid_input(
                "PCAD_V1",
                format!("line {line_num}: unexpected field `{k}` in `{record}`"),
            ));
        }
    }
    Ok(())
}

fn unquote_field(raw: &str, field: &str, line_num: usize) -> Result<String, ParametricError> {
    if raw.len() < 2 || !raw.starts_with('"') || !raw.ends_with('"') {
        return Err(ParametricError::invalid_input(
            field,
            format!("line {line_num}: expected quoted string for `{field}`, got `{raw}`"),
        ));
    }
    Ok(raw[1..raw.len() - 1].to_string())
}

fn parse_strict_u32(s: &str, field: &str) -> Result<u32, ParametricError> {
    let v = parse_strict_u64(s, field)?;
    u32::try_from(v).map_err(|_| ParametricError::out_of_band(field, format!("{s} exceeds u32")))
}

fn fmt_f64(v: f64) -> String {
    let clean = if v == 0.0 { 0.0 } else { v };
    format!("{clean}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ChamferSpec;
    use std::path::PathBuf;

    fn test_config() -> ParametricConfig {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        ParametricConfig::load_from_crate_dir(&crate_dir).unwrap()
    }

    fn sample_doc_and_hist(cfg: &ParametricConfig) -> (PartDocument, CommandHistory) {
        let mut doc = PartDocument::new();
        let mut hist = CommandHistory::new();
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
                        x: 20.0,
                        y: 0.0,
                    },
                    SketchPoint {
                        id: 2,
                        x: 20.0,
                        y: 10.0,
                    },
                    SketchPoint {
                        id: 3,
                        x: 0.0,
                        y: 10.0,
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
                        value_mm: 20.0,
                    },
                    SketchConstraint::Vertical { p1: 1, p2: 2 },
                    SketchConstraint::NamedDimension {
                        name: "d".into(),
                        p1: 1,
                        p2: 2,
                        axis: DimensionAxis::Y,
                        value_mm: 10.0,
                    },
                    SketchConstraint::Horizontal { p1: 3, p2: 2 },
                    SketchConstraint::Vertical { p1: 0, p2: 3 },
                ],
            }),
        };
        let f2 = FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: 30.0,
                height_dim_name: Some("h".into()),
                direction_sign: 1,
            }),
        };
        let f3 = FeatureNode {
            id: FeatureId(3),
            kind: FeatureKind::Chamfer(ChamferSpec {
                target_solid: FeatureId(2),
                edge: SemanticRef::EdgeBySharedFaces {
                    face_a: Box::new(SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(2),
                        role: TopoRole::SideWall(0),
                        local_id: 0,
                    }),
                    face_b: Box::new(SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(2),
                        role: TopoRole::SideWall(1),
                        local_id: 1,
                    }),
                    tag: None,
                },
                distance_mm: 1.5,
            }),
        };
        hist.apply_and_record(&mut doc, Command::AddFeature(f1), cfg)
            .unwrap();
        hist.apply_and_record(&mut doc, Command::AddFeature(f2), cfg)
            .unwrap();
        hist.apply_and_record(&mut doc, Command::AddFeature(f3), cfg)
            .unwrap();
        hist.apply_and_record(
            &mut doc,
            Command::EditDimension {
                feature_id: FeatureId(1),
                dim_name: "w".into(),
                old_value_mm: 20.0,
                new_value_mm: 24.0,
            },
            cfg,
        )
        .unwrap();
        doc.revision = 4;
        (doc, hist)
    }

    #[test]
    fn pcad_v1_round_trip_and_hostile_rejections() {
        let cfg = test_config();
        let (doc, hist) = sample_doc_and_hist(&cfg);

        let encoded = encode_document(&doc, &hist, &cfg).unwrap();
        let (dec_doc, dec_hist) = decode_document(&encoded, &cfg).unwrap();
        assert_eq!(doc, dec_doc);
        assert_eq!(hist, dec_hist);
        assert_eq!(encode_document(&dec_doc, &dec_hist, &cfg).unwrap(), encoded);

        // History log round-trip
        let hlog = encode_history_log(&hist, &cfg).unwrap();
        let dec_hlog = decode_history_log(&hlog, &cfg).unwrap();
        assert_eq!(hist, dec_hlog);

        // Hostile rejections
        assert!(decode_document("", &cfg).is_err());
        assert!(decode_document(&encoded.replace("PCAD_V1\n", "PCAD_V2\n"), &cfg).is_err());
        assert!(decode_document(&encoded.replace("version=1", "version=99"), &cfg).is_err());
        assert!(decode_document(&encoded.replace('\n', "\r\n"), &cfg).is_err());
        assert!(decode_document(&format!("{encoded}TRAILING_JUNK\n"), &cfg).is_err());
        assert!(decode_document(&encoded.replace("value_mm=24", "value_mm=NaN"), &cfg).is_err());
        assert!(decode_document(&encoded.replace("value_mm=24", "value_mm=1e-310"), &cfg).is_err());
        assert!(
            decode_document(&encoded.replace("feature_count=3", "feature_count=4"), &cfg).is_err()
        );
    }
}
