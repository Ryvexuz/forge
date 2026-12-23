//! Fail-closed persistence for the CAD Studio workspace and OCCT parametric CAD part
//! (`StudioSessionData::studio_docs` key `"cad"`).
//!
//! Two-phase atomic restore contract:
//! - [`capture`] serializes the CAD workspace state (`CadStudioState`) and any active parametric
//!   OCCT part (`ActiveCadPart`, serialized via `OcctPartSession::save_to_string`) into canonical
//!   JSON, returning `Ok(None)` when CAD is completely untouched at default state.
//! - [`prepare`] parses and validates the payload purely without mutating `DesktopStudioApp`.
//!   When the native OCCT library is available, embedded `PCAD_V1` parts are rebuilt via
//!   `OcctPartSession::load_from_str`; when OCCT is absent, `PCAD_V1` syntax, bounds, DAG
//!   acyclicity, and command history are still strictly validated in pure Rust and preserved in a
//!   [`crate::cad_workspace::DeferredCadPart`] so valid projects round-trip without panicking while
//!   corrupt payloads always fail closed.
//! - [`install`] applies a validated [`PreparedCadPart`] infallibly to `DesktopStudioApp`.

use std::collections::BTreeMap;

use brep_kernel::brep::TopoRole;
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical};
use foundation::sha256::Sha256Hasher;
use parametric_cad::history::{Command, CommandHistory};
use parametric_cad::model::{
    BooleanOpKind, CylinderEnd, DimensionAxis, EdgeSelector, FeatureId, FeatureKind, FeatureNode,
    GeometricConstraint, PartDocument, ProfileSegment2D, SemanticRef, SketchConstraint,
    SketchPlane, SketchPoint, SketchSegment,
};

use crate::cad_workspace::{
    ActiveCadPart, CadPreset, OcctBrepPreset, is_occt_available, validate_cad_part_id,
    validate_cad_tessellation_deflection,
};
use crate::studio_shell::CadStudioState;

/// Canonical `StudioSessionData::studio_docs` key (matches `StudioDoc::Cad.doc_name()`).
pub const DOC_KEY: &str = "cad";

/// Self-identifying format tag stored inside the JSON envelope.
pub const FORMAT_TAG: &str = "broadsword.cad_part";

/// Supported schema version for `"cad"` project documents.
pub const FORMAT_VERSION: u64 = 1;

/// Maximum accepted payload size (2 MiB, bounded comfortably below `session::MAX_DOCS_BYTES`).
pub const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

const MAX_JSON_DEPTH: usize = 16;
const MAX_PCAD_BYTES: usize = 2 * 1024 * 1024;
const MIN_DIM_M: f32 = 1e-4;
const MAX_DIM_M: f32 = 10.0;
const MAX_FILLET_M: f32 = 5.0;
const MAX_FILLET_TO_MIN_DIM_RATIO: f32 = 0.49;
const MAX_METRIC_BYTES: usize = 256 << 20;
const MAX_METRIC_COUNT: usize = 100_000_000;

const ROOT_KEYS: &[&str] = &["cad_state", "format", "occt_part", "version"];
const CAD_STATE_KEYS: &[&str] = &[
    "dims_m",
    "fillet_r_m",
    "last_gcode_bytes",
    "last_step_bytes",
    "last_step_face_count",
    "last_stl_bytes",
    "last_tri_count",
    "last_vert_count",
    "solid_kind_idx",
];
const OCCT_PART_KEYS: &[&str] = &[
    "part_id",
    "pcad_v1",
    "preset",
    "tess_ang_deflection_rad",
    "tess_lin_deflection_mm",
];

/// Fully validated CAD workspace and optional OCCT parametric part ready for infallible install.
pub struct PreparedCadPart {
    cad_state: CadStudioState,
    active_part: Option<ActiveCadPart>,
}

impl PreparedCadPart {
    pub fn cad_state(&self) -> &CadStudioState {
        &self.cad_state
    }

    pub fn active_part(&self) -> Option<&ActiveCadPart> {
        self.active_part.as_ref()
    }

    pub fn has_live_occt(&self) -> bool {
        self.active_part
            .as_ref()
            .is_some_and(ActiveCadPart::is_live)
    }
}

/// Captures the CAD Studio workspace and optional OCCT parametric part into canonical JSON.
///
/// Returns `Ok(None)` when `app.workspace.interactive.cad` is at fresh default state and no
/// OCCT parametric part is active, keeping untouched projects compact.
pub fn capture(app: &crate::DesktopStudioApp) -> Result<Option<String>, String> {
    let cad = &app.workspace.interactive.cad;
    let active = app.cad_part.as_ref();
    if active.is_none() && cad_state_is_default(cad) {
        return Ok(None);
    }
    let encoded = encode_cad_part(cad, active)?;
    Ok(Some(encoded))
}

/// Parses and validates a persisted `"cad"` document payload without mutating `DesktopStudioApp`.
pub fn prepare(payload: &str) -> Result<PreparedCadPart, String> {
    prepare_with_occt(payload, is_occt_available())
}

/// Infallibly installs a validated [`PreparedCadPart`] into `DesktopStudioApp`.
pub fn install(app: &mut crate::DesktopStudioApp, prepared: PreparedCadPart) {
    app.workspace.interactive.cad = prepared.cad_state;
    app.cad_part = prepared.active_part;
    app.cached_occt_cad_vis_mesh = None;
}

/// Resets CAD studio document fields that are not carried by legacy `BSSESSION 1` settings when
/// opening a project with no `"cad"` document entry.
pub fn reset(app: &mut crate::DesktopStudioApp) {
    let defaults = CadStudioState::default();
    let cad = &mut app.workspace.interactive.cad;
    cad.dims_m = defaults.dims_m;
    cad.last_step_bytes = 0;
    cad.last_stl_bytes = 0;
    cad.last_gcode_bytes = 0;
    cad.last_tri_count = 0;
    cad.last_vert_count = 0;
    cad.last_step_face_count = 0;
    app.cad_part = None;
    app.cached_occt_cad_vis_mesh = None;
}

/// Computes a deterministic SHA-256 digest of all persisted CAD workspace and OCCT part state
/// by streaming directly into [`Sha256Hasher`] without serializing `PCAD_V1` or allocating
/// intermediate buffers.
pub fn state_digest(app: &crate::DesktopStudioApp) -> Result<[u8; 32], String> {
    let mut h = Sha256Hasher::new();
    let cad = &app.workspace.interactive.cad;
    hash_u64(&mut h, cad.solid_kind_idx as u64);
    for d in cad.dims_m {
        hash_f32(&mut h, d);
    }
    hash_f32(&mut h, cad.fillet_r_m);
    hash_u64(&mut h, cad.last_step_bytes as u64);
    hash_u64(&mut h, cad.last_stl_bytes as u64);
    hash_u64(&mut h, cad.last_gcode_bytes as u64);
    hash_u64(&mut h, cad.last_tri_count as u64);
    hash_u64(&mut h, cad.last_vert_count as u64);
    hash_u64(&mut h, cad.last_step_face_count as u64);
    match app.cad_part.as_ref() {
        Some(part) => {
            h.update(&[1]);
            hash_active_cad_part(&mut h, part);
        }
        None => h.update(&[0]),
    }
    Ok(h.finalize())
}

#[inline]
fn hash_u8(h: &mut Sha256Hasher, v: u8) {
    h.update(&[v]);
}

#[inline]
fn hash_bool(h: &mut Sha256Hasher, v: bool) {
    h.update(&[u8::from(v)]);
}

#[inline]
fn hash_i8(h: &mut Sha256Hasher, v: i8) {
    h.update(&v.to_le_bytes());
}

#[inline]
fn hash_u32(h: &mut Sha256Hasher, v: u32) {
    h.update(&v.to_le_bytes());
}

#[inline]
fn hash_u64(h: &mut Sha256Hasher, v: u64) {
    h.update(&v.to_le_bytes());
}

#[inline]
fn hash_f32(h: &mut Sha256Hasher, v: f32) {
    h.update(&v.to_bits().to_le_bytes());
}

#[inline]
fn hash_f64(h: &mut Sha256Hasher, v: f64) {
    h.update(&v.to_bits().to_le_bytes());
}

#[inline]
fn hash_str(h: &mut Sha256Hasher, s: &str) {
    hash_u64(h, s.len() as u64);
    h.update(s.as_bytes());
}

#[inline]
fn hash_opt_str(h: &mut Sha256Hasher, s: Option<&str>) {
    match s {
        Some(s) => {
            hash_u8(h, 1);
            hash_str(h, s);
        }
        None => hash_u8(h, 0),
    }
}

#[inline]
fn hash_opt_feature_id(h: &mut Sha256Hasher, id: Option<FeatureId>) {
    match id {
        Some(id) => {
            hash_u8(h, 1);
            hash_u64(h, id.0);
        }
        None => hash_u8(h, 0),
    }
}

fn hash_active_cad_part(h: &mut Sha256Hasher, part: &ActiveCadPart) {
    hash_str(h, part.part_id());
    hash_opt_str(h, part.preset().map(OcctBrepPreset::name));
    hash_f64(h, part.tess_lin_deflection_mm());
    hash_f64(h, part.tess_ang_deflection_rad());
    hash_u64(h, part.revision());
    hash_part_document(h, part.document());
    hash_command_history(h, part.history());
}

fn hash_part_document(h: &mut Sha256Hasher, doc: &PartDocument) {
    hash_str(h, &doc.unit);
    hash_u64(h, doc.revision);
    hash_u64(h, doc.suppressed.len() as u64);
    for id in &doc.suppressed {
        hash_u64(h, id.0);
    }
    hash_u64(h, doc.features.len() as u64);
    for node in &doc.features {
        hash_feature_node(h, node);
    }
}

fn hash_command_history(h: &mut Sha256Hasher, history: &CommandHistory) {
    hash_u64(h, history.cursor() as u64);
    let entries = history.entries();
    hash_u64(h, entries.len() as u64);
    for cmd in entries {
        hash_command(h, cmd);
    }
}

fn hash_command(h: &mut Sha256Hasher, cmd: &Command) {
    match cmd {
        Command::AddFeature(node) => {
            hash_u8(h, 0);
            hash_feature_node(h, node);
        }
        Command::SetSuppressed {
            feature_id,
            suppressed,
        } => {
            hash_u8(h, 1);
            hash_u64(h, feature_id.0);
            hash_bool(h, *suppressed);
        }
        Command::EditDimension {
            feature_id,
            dim_name,
            old_value_mm,
            new_value_mm,
        } => {
            hash_u8(h, 2);
            hash_u64(h, feature_id.0);
            hash_str(h, dim_name);
            hash_f64(h, *old_value_mm);
            hash_f64(h, *new_value_mm);
        }
        Command::EditFeatureParam {
            feature_id,
            param_name,
            old_value_mm,
            new_value_mm,
        } => {
            hash_u8(h, 3);
            hash_u64(h, feature_id.0);
            hash_str(h, param_name);
            hash_f64(h, *old_value_mm);
            hash_f64(h, *new_value_mm);
        }
        Command::Group { label, commands } => {
            hash_u8(h, 4);
            hash_str(h, label);
            hash_u64(h, commands.len() as u64);
            for sub in commands {
                hash_command(h, sub);
            }
        }
        Command::AddSketchConstraint {
            feature_id,
            constraint,
        } => {
            hash_u8(h, 5);
            hash_u64(h, feature_id.0);
            hash_geometric_constraint(h, constraint);
        }
    }
}

fn hash_feature_node(h: &mut Sha256Hasher, node: &FeatureNode) {
    hash_u64(h, node.id.0);
    match &node.kind {
        FeatureKind::Sketch(s) => {
            hash_u8(h, 0);
            hash_sketch_plane(h, &s.plane);
            hash_sketch_points(h, &s.points);
            hash_sketch_segments(h, &s.segments);
            hash_u64(h, s.constraints.len() as u64);
            for c in &s.constraints {
                hash_sketch_constraint(h, c);
            }
        }
        FeatureKind::Extrude(e) => {
            hash_u8(h, 1);
            hash_u64(h, e.sketch.0);
            hash_opt_feature_id(h, e.base_solid);
            hash_opt_semantic_ref(h, e.attach_face.as_ref());
            hash_f64(h, e.height_mm);
            hash_opt_str(h, e.height_dim_name.as_deref());
            hash_i8(h, e.direction_sign);
        }
        FeatureKind::Revolve(r) => {
            hash_u8(h, 2);
            hash_u64(h, r.sketch.0);
            hash_f64(h, r.axis_origin[0]);
            hash_f64(h, r.axis_origin[1]);
            hash_f64(h, r.axis_dir[0]);
            hash_f64(h, r.axis_dir[1]);
            hash_f64(h, r.angle_deg);
        }
        FeatureKind::Fillet(f) => {
            hash_u8(h, 3);
            hash_u64(h, f.target_solid.0);
            hash_semantic_ref(h, &f.edge);
            hash_f64(h, f.radius_mm);
        }
        FeatureKind::Chamfer(c) => {
            hash_u8(h, 4);
            hash_u64(h, c.target_solid.0);
            hash_semantic_ref(h, &c.edge);
            hash_f64(h, c.distance_mm);
        }
        FeatureKind::CircleSketch(cs) => {
            hash_u8(h, 5);
            hash_sketch_plane(h, &cs.plane);
            hash_f64(h, cs.center_u_mm);
            hash_f64(h, cs.center_v_mm);
            hash_f64(h, cs.radius_mm);
            hash_opt_str(h, cs.radius_dim_name.as_deref());
        }
        FeatureKind::ProfileSketch(ps) => {
            hash_u8(h, 6);
            hash_sketch_plane(h, &ps.plane);
            hash_profile_loop(h, &ps.outer);
            hash_u64(h, ps.holes.len() as u64);
            for hole in &ps.holes {
                hash_profile_loop(h, hole);
            }
        }
        FeatureKind::ExtrudeCut(ec) => {
            hash_u8(h, 7);
            hash_u64(h, ec.sketch.0);
            hash_u64(h, ec.target_solid.0);
            hash_f64(h, ec.depth_mm);
            hash_opt_str(h, ec.depth_dim_name.as_deref());
            hash_i8(h, ec.direction_sign);
            hash_bool(h, ec.through_all);
        }
        FeatureKind::Boolean(b) => {
            hash_u8(h, 8);
            let op_tag = match b.op {
                BooleanOpKind::Fuse => 0,
                BooleanOpKind::Cut => 1,
                BooleanOpKind::Common => 2,
            };
            hash_u8(h, op_tag);
            hash_u64(h, b.target_solid.0);
            hash_u64(h, b.tool_solid.0);
        }
        FeatureKind::Hole(hole) => {
            hash_u8(h, 9);
            hash_u64(h, hole.target_solid.0);
            hash_sketch_plane(h, &hole.plane);
            hash_u64(h, hole.centers_uv.len() as u64);
            for c in &hole.centers_uv {
                hash_f64(h, c[0]);
                hash_f64(h, c[1]);
            }
            hash_f64(h, hole.radius_mm);
            hash_opt_str(h, hole.radius_dim_name.as_deref());
            hash_f64(h, hole.depth_mm);
            hash_opt_str(h, hole.depth_dim_name.as_deref());
            hash_i8(h, hole.direction_sign);
            hash_bool(h, hole.through_all);
        }
        FeatureKind::FilletSet(fs) => {
            hash_u8(h, 10);
            hash_u64(h, fs.target_solid.0);
            hash_edge_selector(h, &fs.selector);
            hash_f64(h, fs.radius_mm);
            hash_opt_str(h, fs.radius_dim_name.as_deref());
        }
        FeatureKind::ConstrainedSketch(cs) => {
            hash_u8(h, 11);
            hash_sketch_plane(h, &cs.plane);
            hash_sketch_points(h, &cs.points);
            hash_sketch_segments(h, &cs.segments);
            hash_u64(h, cs.constraints.len() as u64);
            for c in &cs.constraints {
                hash_geometric_constraint(h, c);
            }
        }
    }
}

fn hash_topo_role(h: &mut Sha256Hasher, role: TopoRole) {
    match role {
        TopoRole::CapStart => hash_u8(h, 0),
        TopoRole::CapEnd => hash_u8(h, 1),
        TopoRole::SideWall(id) => {
            hash_u8(h, 2);
            hash_u32(h, id);
        }
        TopoRole::RevolveStep(id) => {
            hash_u8(h, 3);
            hash_u32(h, id);
        }
        TopoRole::RevolveOuter(id) => {
            hash_u8(h, 4);
            hash_u32(h, id);
        }
        TopoRole::FilletCyl(id) => {
            hash_u8(h, 5);
            hash_u32(h, id);
        }
        TopoRole::ChamferBevel(id) => {
            hash_u8(h, 6);
            hash_u32(h, id);
        }
        TopoRole::BossWall(id) => {
            hash_u8(h, 7);
            hash_u32(h, id);
        }
        TopoRole::BossTop => hash_u8(h, 8),
        TopoRole::Imported(id) => {
            hash_u8(h, 9);
            hash_u32(h, id);
        }
    }
}

fn hash_semantic_ref(h: &mut Sha256Hasher, r: &SemanticRef) {
    match r {
        SemanticRef::EdgeByProvenance {
            owner_feature,
            role,
            local_id,
        } => {
            hash_u8(h, 0);
            hash_u64(h, owner_feature.0);
            hash_topo_role(h, *role);
            hash_u32(h, *local_id);
        }
        SemanticRef::FaceByProvenance {
            owner_feature,
            role,
            local_id,
        } => {
            hash_u8(h, 1);
            hash_u64(h, owner_feature.0);
            hash_topo_role(h, *role);
            hash_u32(h, *local_id);
        }
        SemanticRef::EdgeBySharedFaces {
            face_a,
            face_b,
            tag,
        } => {
            hash_u8(h, 2);
            hash_semantic_ref(h, face_a);
            hash_semantic_ref(h, face_b);
            match tag {
                Some(t) => {
                    hash_u8(h, 1);
                    hash_u32(h, *t);
                }
                None => hash_u8(h, 0),
            }
        }
    }
}

fn hash_opt_semantic_ref(h: &mut Sha256Hasher, r: Option<&SemanticRef>) {
    match r {
        Some(r) => {
            hash_u8(h, 1);
            hash_semantic_ref(h, r);
        }
        None => hash_u8(h, 0),
    }
}

fn hash_sketch_plane(h: &mut Sha256Hasher, plane: &SketchPlane) {
    match plane {
        SketchPlane::XY => hash_u8(h, 0),
        SketchPlane::XZ => hash_u8(h, 1),
        SketchPlane::YZ => hash_u8(h, 2),
        SketchPlane::OnParentFace { parent, face } => {
            hash_u8(h, 3);
            hash_u64(h, parent.0);
            hash_semantic_ref(h, face);
        }
    }
}

fn hash_sketch_points(h: &mut Sha256Hasher, points: &[SketchPoint]) {
    hash_u64(h, points.len() as u64);
    for pt in points {
        hash_u32(h, pt.id);
        hash_f64(h, pt.x);
        hash_f64(h, pt.y);
    }
}

fn hash_sketch_segments(h: &mut Sha256Hasher, segments: &[SketchSegment]) {
    hash_u64(h, segments.len() as u64);
    for seg in segments {
        hash_u32(h, seg.id);
        hash_u32(h, seg.start);
        hash_u32(h, seg.end);
    }
}

fn hash_sketch_constraint(h: &mut Sha256Hasher, c: &SketchConstraint) {
    match c {
        SketchConstraint::FixedPoint { point, x, y } => {
            hash_u8(h, 0);
            hash_u32(h, *point);
            hash_f64(h, *x);
            hash_f64(h, *y);
        }
        SketchConstraint::Coincident { p1, p2 } => {
            hash_u8(h, 1);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
        }
        SketchConstraint::Horizontal { p1, p2 } => {
            hash_u8(h, 2);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
        }
        SketchConstraint::Vertical { p1, p2 } => {
            hash_u8(h, 3);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
        }
        SketchConstraint::DistanceX { p1, p2, value_mm } => {
            hash_u8(h, 4);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
            hash_f64(h, *value_mm);
        }
        SketchConstraint::DistanceY { p1, p2, value_mm } => {
            hash_u8(h, 5);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
            hash_f64(h, *value_mm);
        }
        SketchConstraint::Distance { p1, p2, value_mm } => {
            hash_u8(h, 6);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
            hash_f64(h, *value_mm);
        }
        SketchConstraint::NamedDimension {
            name,
            p1,
            p2,
            axis,
            value_mm,
        } => {
            hash_u8(h, 7);
            hash_str(h, name);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
            let axis_tag = match axis {
                DimensionAxis::X => 0,
                DimensionAxis::Y => 1,
                DimensionAxis::Euclidean => 2,
            };
            hash_u8(h, axis_tag);
            hash_f64(h, *value_mm);
        }
    }
}

fn hash_geometric_constraint(h: &mut Sha256Hasher, c: &GeometricConstraint) {
    match c {
        GeometricConstraint::Fix { point, x, y } => {
            hash_u8(h, 0);
            hash_u32(h, *point);
            hash_f64(h, *x);
            hash_f64(h, *y);
        }
        GeometricConstraint::Coincident { p1, p2 } => {
            hash_u8(h, 1);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
        }
        GeometricConstraint::Horizontal { segment } => {
            hash_u8(h, 2);
            hash_u32(h, *segment);
        }
        GeometricConstraint::Vertical { segment } => {
            hash_u8(h, 3);
            hash_u32(h, *segment);
        }
        GeometricConstraint::Parallel {
            segment_a,
            segment_b,
        } => {
            hash_u8(h, 4);
            hash_u32(h, *segment_a);
            hash_u32(h, *segment_b);
        }
        GeometricConstraint::Perpendicular {
            segment_a,
            segment_b,
        } => {
            hash_u8(h, 5);
            hash_u32(h, *segment_a);
            hash_u32(h, *segment_b);
        }
        GeometricConstraint::Distance {
            p1,
            p2,
            value_mm,
            dim_name,
        } => {
            hash_u8(h, 6);
            hash_u32(h, *p1);
            hash_u32(h, *p2);
            hash_f64(h, *value_mm);
            hash_opt_str(h, dim_name.as_deref());
        }
    }
}

fn hash_profile_loop(h: &mut Sha256Hasher, segs: &[ProfileSegment2D]) {
    hash_u64(h, segs.len() as u64);
    for seg in segs {
        match seg {
            ProfileSegment2D::Line { start, end } => {
                hash_u8(h, 0);
                hash_f64(h, start[0]);
                hash_f64(h, start[1]);
                hash_f64(h, end[0]);
                hash_f64(h, end[1]);
            }
            ProfileSegment2D::Arc3Pt { start, mid, end } => {
                hash_u8(h, 1);
                hash_f64(h, start[0]);
                hash_f64(h, start[1]);
                hash_f64(h, mid[0]);
                hash_f64(h, mid[1]);
                hash_f64(h, end[0]);
                hash_f64(h, end[1]);
            }
            ProfileSegment2D::Circle { center, radius_mm } => {
                hash_u8(h, 2);
                hash_f64(h, center[0]);
                hash_f64(h, center[1]);
                hash_f64(h, *radius_mm);
            }
        }
    }
}

fn hash_edge_selector(h: &mut Sha256Hasher, sel: &EdgeSelector) {
    match sel {
        EdgeSelector::AllEdges => hash_u8(h, 0),
        EdgeSelector::CircularJunction {
            cylinder_feature,
            end,
        } => {
            hash_u8(h, 1);
            hash_u64(h, cylinder_feature.0);
            let end_tag = match end {
                CylinderEnd::Start => 0,
                CylinderEnd::End => 1,
            };
            hash_u8(h, end_tag);
        }
        EdgeSelector::PrismSideEdges { prism_feature } => {
            hash_u8(h, 2);
            hash_u64(h, prism_feature.0);
        }
        EdgeSelector::NearPoint { point_mm, tol_mm } => {
            hash_u8(h, 3);
            hash_f64(h, point_mm[0]);
            hash_f64(h, point_mm[1]);
            hash_f64(h, point_mm[2]);
            hash_f64(h, *tol_mm);
        }
    }
}

fn cad_state_is_default(cad: &CadStudioState) -> bool {
    cad_state_eq(cad, &CadStudioState::default())
}

fn cad_state_eq(a: &CadStudioState, b: &CadStudioState) -> bool {
    a.solid_kind_idx == b.solid_kind_idx
        && a.dims_m[0].to_bits() == b.dims_m[0].to_bits()
        && a.dims_m[1].to_bits() == b.dims_m[1].to_bits()
        && a.dims_m[2].to_bits() == b.dims_m[2].to_bits()
        && a.fillet_r_m.to_bits() == b.fillet_r_m.to_bits()
        && a.last_step_bytes == b.last_step_bytes
        && a.last_stl_bytes == b.last_stl_bytes
        && a.last_gcode_bytes == b.last_gcode_bytes
        && a.last_tri_count == b.last_tri_count
        && a.last_vert_count == b.last_vert_count
        && a.last_step_face_count == b.last_step_face_count
}

fn validate_cad_studio_state(cad: &CadStudioState) -> Result<(), String> {
    if cad.solid_kind_idx >= CadPreset::ALL.len() {
        return Err(format!(
            "CAD solid_kind_idx {} out of range (expected 0..{})",
            cad.solid_kind_idx,
            CadPreset::ALL.len()
        ));
    }
    let mut min_dim = f32::INFINITY;
    for (axis, &d) in cad.dims_m.iter().enumerate() {
        if !d.is_finite() || !(MIN_DIM_M..=MAX_DIM_M).contains(&d) {
            return Err(format!(
                "CAD dims_m[{axis}]={d} is invalid (expected finite {MIN_DIM_M}..={MAX_DIM_M} m)"
            ));
        }
        min_dim = min_dim.min(d);
    }
    let max_fillet = (min_dim * MAX_FILLET_TO_MIN_DIM_RATIO).min(MAX_FILLET_M);
    if !cad.fillet_r_m.is_finite() || cad.fillet_r_m < 0.0 || cad.fillet_r_m > max_fillet {
        return Err(format!(
            "CAD fillet_r_m={} is invalid (expected finite 0.0..={max_fillet:.6} m)",
            cad.fillet_r_m
        ));
    }
    for (name, val, limit) in [
        ("last_step_bytes", cad.last_step_bytes, MAX_METRIC_BYTES),
        ("last_stl_bytes", cad.last_stl_bytes, MAX_METRIC_BYTES),
        ("last_gcode_bytes", cad.last_gcode_bytes, MAX_METRIC_BYTES),
        ("last_tri_count", cad.last_tri_count, MAX_METRIC_COUNT),
        ("last_vert_count", cad.last_vert_count, MAX_METRIC_COUNT),
        (
            "last_step_face_count",
            cad.last_step_face_count,
            MAX_METRIC_COUNT,
        ),
    ] {
        if val > limit {
            return Err(format!("CAD {name}={val} exceeds limit {limit}"));
        }
    }
    Ok(())
}

fn encode_cad_part(
    cad: &CadStudioState,
    active_part: Option<&ActiveCadPart>,
) -> Result<String, String> {
    validate_cad_studio_state(cad)?;

    let mut cad_obj = BTreeMap::new();
    cad_obj.insert(
        "solid_kind_idx".into(),
        JsonValue::Int(cad.solid_kind_idx as i64),
    );
    cad_obj.insert(
        "dims_m".into(),
        JsonValue::Array(
            cad.dims_m
                .into_iter()
                .map(|v| JsonValue::Float(f64::from(v)))
                .collect(),
        ),
    );
    cad_obj.insert(
        "fillet_r_m".into(),
        JsonValue::Float(f64::from(if cad.fillet_r_m == 0.0 {
            0.0
        } else {
            cad.fillet_r_m
        })),
    );
    cad_obj.insert(
        "last_step_bytes".into(),
        JsonValue::Int(cad.last_step_bytes as i64),
    );
    cad_obj.insert(
        "last_stl_bytes".into(),
        JsonValue::Int(cad.last_stl_bytes as i64),
    );
    cad_obj.insert(
        "last_gcode_bytes".into(),
        JsonValue::Int(cad.last_gcode_bytes as i64),
    );
    cad_obj.insert(
        "last_tri_count".into(),
        JsonValue::Int(cad.last_tri_count as i64),
    );
    cad_obj.insert(
        "last_vert_count".into(),
        JsonValue::Int(cad.last_vert_count as i64),
    );
    cad_obj.insert(
        "last_step_face_count".into(),
        JsonValue::Int(cad.last_step_face_count as i64),
    );

    let occt_val = match active_part {
        Some(part) => {
            validate_cad_part_id(part.part_id())?;
            validate_cad_tessellation_deflection(
                part.tess_lin_deflection_mm(),
                part.tess_ang_deflection_rad(),
            )?;
            let pcad_v1 = part.save_pcad_string()?;
            if pcad_v1.is_empty() || pcad_v1.len() > MAX_PCAD_BYTES {
                return Err(format!(
                    "CAD PCAD_V1 payload length {} out of bounds (1..={MAX_PCAD_BYTES})",
                    pcad_v1.len()
                ));
            }
            let mut occt_obj = BTreeMap::new();
            occt_obj.insert("part_id".into(), JsonValue::String(part.part_id().into()));
            occt_obj.insert(
                "preset".into(),
                match part.preset() {
                    Some(preset) => JsonValue::String(preset.name().into()),
                    None => JsonValue::Null,
                },
            );
            occt_obj.insert(
                "tess_lin_deflection_mm".into(),
                JsonValue::Float(part.tess_lin_deflection_mm()),
            );
            occt_obj.insert(
                "tess_ang_deflection_rad".into(),
                JsonValue::Float(part.tess_ang_deflection_rad()),
            );
            occt_obj.insert("pcad_v1".into(), JsonValue::String(pcad_v1));
            JsonValue::Object(occt_obj)
        }
        None => JsonValue::Null,
    };

    let mut root = BTreeMap::new();
    root.insert("format".into(), JsonValue::String(FORMAT_TAG.into()));
    root.insert("version".into(), JsonValue::Int(FORMAT_VERSION as i64));
    root.insert("cad_state".into(), JsonValue::Object(cad_obj));
    root.insert("occt_part".into(), occt_val);

    let encoded = to_json_canonical(&JsonValue::Object(root))
        .map_err(|e| format!("failed to encode CAD project document: {e}"))?;
    if encoded.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "encoded CAD project document ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            encoded.len()
        ));
    }
    Ok(encoded)
}

pub(super) fn prepare_with_occt(
    payload: &str,
    allow_live_occt: bool,
) -> Result<PreparedCadPart, String> {
    if payload.is_empty() {
        return Err("CAD project document payload is empty".into());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "CAD project document payload ({} bytes) exceeds limit ({MAX_PAYLOAD_BYTES} bytes)",
            payload.len()
        ));
    }
    let root = parse_json_with_options(
        payload,
        JsonOptions::strict(MAX_PAYLOAD_BYTES, MAX_JSON_DEPTH),
    )
    .map_err(|e| format!("malformed CAD project document JSON: {e}"))?;

    let root_obj = require_exact_object(&root, ROOT_KEYS, "root")?;

    let format = root_obj
        .get("format")
        .and_then(JsonValue::as_str)
        .ok_or("CAD project document missing string `format`")?;
    if format != FORMAT_TAG {
        return Err(format!(
            "unsupported CAD project document format `{format}` (expected `{FORMAT_TAG}`)"
        ));
    }

    let version = root_obj
        .get("version")
        .and_then(JsonValue::as_u64)
        .ok_or("CAD project document missing integer `version`")?;
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported CAD project document version {version} (expected {FORMAT_VERSION})"
        ));
    }

    let cad_state = parse_cad_state(
        root_obj
            .get("cad_state")
            .ok_or("CAD project document missing `cad_state`")?,
    )?;

    let occt_val = root_obj
        .get("occt_part")
        .ok_or("CAD project document missing `occt_part`")?;
    let active_part = match occt_val {
        JsonValue::Null => None,
        JsonValue::Object(_) => Some(parse_occt_part(occt_val, allow_live_occt)?),
        _ => return Err("CAD project document `occt_part` must be an object or null".into()),
    };

    Ok(PreparedCadPart {
        cad_state,
        active_part,
    })
}

fn require_exact_object<'a>(
    val: &'a JsonValue,
    expected_keys: &[&str],
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, String> {
    let map = val
        .as_object()
        .ok_or_else(|| format!("CAD project document `{context}` must be a JSON object"))?;
    for &key in expected_keys {
        if !map.contains_key(key) {
            return Err(format!(
                "CAD project document `{context}` missing required field `{key}`"
            ));
        }
    }
    for key in map.keys() {
        if !expected_keys.contains(&key.as_str()) {
            return Err(format!(
                "CAD project document `{context}` contains unknown field `{key}`"
            ));
        }
    }
    Ok(map)
}

fn require_strict_usize(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
    max: usize,
) -> Result<usize, String> {
    let raw = map
        .get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("CAD field `{key}` must be a non-negative integer"))?;
    let val = usize::try_from(raw)
        .map_err(|_| format!("CAD field `{key}` value {raw} overflows usize"))?;
    if val > max {
        return Err(format!("CAD field `{key}` value {val} exceeds limit {max}"));
    }
    Ok(val)
}

fn require_finite_f32(val: &JsonValue, name: &str) -> Result<f32, String> {
    let raw = val
        .as_f64()
        .ok_or_else(|| format!("CAD field `{name}` must be a finite number"))?;
    let out = raw as f32;
    if !out.is_finite() {
        return Err(format!("CAD field `{name}` is not finite"));
    }
    Ok(out)
}

fn parse_cad_state(val: &JsonValue) -> Result<CadStudioState, String> {
    let map = require_exact_object(val, CAD_STATE_KEYS, "cad_state")?;

    let solid_kind_idx = require_strict_usize(map, "solid_kind_idx", CadPreset::ALL.len() - 1)?;

    let dims_arr = map
        .get("dims_m")
        .and_then(JsonValue::as_array)
        .ok_or("CAD `dims_m` must be an array of 3 numbers")?;
    if dims_arr.len() != 3 {
        return Err(format!(
            "CAD `dims_m` must have length 3, got {}",
            dims_arr.len()
        ));
    }
    let dims_m = [
        require_finite_f32(&dims_arr[0], "dims_m[0]")?,
        require_finite_f32(&dims_arr[1], "dims_m[1]")?,
        require_finite_f32(&dims_arr[2], "dims_m[2]")?,
    ];

    let mut fillet_r_m = require_finite_f32(
        map.get("fillet_r_m").ok_or("CAD missing `fillet_r_m`")?,
        "fillet_r_m",
    )?;
    if fillet_r_m == 0.0 {
        fillet_r_m = 0.0;
    }

    let cad = CadStudioState {
        solid_kind_idx,
        dims_m,
        fillet_r_m,
        last_step_bytes: require_strict_usize(map, "last_step_bytes", MAX_METRIC_BYTES)?,
        last_stl_bytes: require_strict_usize(map, "last_stl_bytes", MAX_METRIC_BYTES)?,
        last_gcode_bytes: require_strict_usize(map, "last_gcode_bytes", MAX_METRIC_BYTES)?,
        last_tri_count: require_strict_usize(map, "last_tri_count", MAX_METRIC_COUNT)?,
        last_vert_count: require_strict_usize(map, "last_vert_count", MAX_METRIC_COUNT)?,
        last_step_face_count: require_strict_usize(map, "last_step_face_count", MAX_METRIC_COUNT)?,
    };
    validate_cad_studio_state(&cad)?;
    Ok(cad)
}

fn parse_occt_part(val: &JsonValue, allow_live_occt: bool) -> Result<ActiveCadPart, String> {
    let map = require_exact_object(val, OCCT_PART_KEYS, "occt_part")?;

    let part_id = map
        .get("part_id")
        .and_then(JsonValue::as_str)
        .ok_or("CAD `occt_part.part_id` must be a string")?;
    validate_cad_part_id(part_id)?;

    let preset = match map
        .get("preset")
        .ok_or("CAD `occt_part` missing `preset`")?
    {
        JsonValue::Null => None,
        JsonValue::String(name) => Some(OcctBrepPreset::from_name(name)?),
        _ => return Err("CAD `occt_part.preset` must be a string or null".into()),
    };

    let tess_lin_deflection_mm = map
        .get("tess_lin_deflection_mm")
        .and_then(JsonValue::as_f64)
        .ok_or("CAD `occt_part.tess_lin_deflection_mm` must be a finite number")?;
    let tess_ang_deflection_rad = map
        .get("tess_ang_deflection_rad")
        .and_then(JsonValue::as_f64)
        .ok_or("CAD `occt_part.tess_ang_deflection_rad` must be a finite number")?;
    validate_cad_tessellation_deflection(tess_lin_deflection_mm, tess_ang_deflection_rad)?;

    let pcad_v1 = map
        .get("pcad_v1")
        .and_then(JsonValue::as_str)
        .ok_or("CAD `occt_part.pcad_v1` must be a string")?;
    if pcad_v1.is_empty() || pcad_v1.len() > MAX_PCAD_BYTES {
        return Err(format!(
            "CAD `occt_part.pcad_v1` length {} out of bounds (1..={MAX_PCAD_BYTES})",
            pcad_v1.len()
        ));
    }

    ActiveCadPart::restore_from_pcad_str_with_occt(
        part_id,
        preset,
        pcad_v1,
        tess_lin_deflection_mm,
        tess_ang_deflection_rad,
        allow_live_occt,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DesktopStudioApp;
    use crate::cad_workspace::{
        CadWorkspace, DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD, DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
        DeferredCadPart,
    };
    use parametric_cad::codec::encode_document;
    use parametric_cad::history::CommandHistory;
    use parametric_cad::occt::{
        FLANGE_SKETCH_ID, FlangedBracketParams, build_flanged_bracket_document,
    };
    use parametric_cad::settings::ParametricConfig;

    fn sample_pcad_v1() -> String {
        let cfg = ParametricConfig::default_config().expect("default parametric config");
        let params = FlangedBracketParams {
            flange_width_mm: 120.0,
            flange_depth_mm: 90.0,
            flange_thickness_mm: 14.0,
            ..FlangedBracketParams::default()
        };
        let doc = build_flanged_bracket_document(params).expect("flanged bracket doc");
        let hist = CommandHistory::new();
        encode_document(&doc, &hist, &cfg).expect("encode PCAD_V1")
    }

    #[test]
    fn default_cad_state_captures_none() {
        let app = DesktopStudioApp::new_cpu_preview();
        assert_eq!(capture(&app).expect("capture default"), None);
    }

    #[test]
    fn workspace_state_roundtrips_without_occt_part() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.cad.solid_kind_idx = 2;
        app.workspace.interactive.cad.dims_m = [0.32, 0.18, 0.12];
        app.workspace.interactive.cad.fillet_r_m = 0.015;
        app.workspace.interactive.cad.last_step_bytes = 4096;
        app.workspace.interactive.cad.last_tri_count = 320;
        app.workspace.interactive.cad.last_vert_count = 162;
        app.workspace.interactive.cad.last_step_face_count = 10;

        let encoded = capture(&app)
            .expect("capture")
            .expect("edited CAD must capture Some");
        let prepared = prepare(&encoded).expect("prepare");
        assert!(prepared.active_part().is_none());

        let mut reopened = DesktopStudioApp::new_cpu_preview();
        install(&mut reopened, prepared);
        assert!(cad_state_eq(
            &reopened.workspace.interactive.cad,
            &app.workspace.interactive.cad
        ));
        assert!(reopened.cad_part.is_none());
        assert_eq!(
            state_digest(&reopened).expect("reopened digest"),
            state_digest(&app).expect("orig digest")
        );
        assert_eq!(
            capture(&reopened).expect("re-capture").as_deref(),
            Some(encoded.as_str())
        );

        reset(&mut reopened);
        assert_eq!(
            reopened.workspace.interactive.cad.dims_m,
            CadStudioState::default().dims_m
        );
        assert_eq!(reopened.workspace.interactive.cad.last_step_bytes, 0);
        assert!(reopened.cad_part.is_none());
    }

    #[test]
    fn deferred_pcad_part_roundtrips_when_occt_is_absent() {
        let pcad = sample_pcad_v1();
        let deferred = DeferredCadPart::from_pcad_str(
            "custom_bracket",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &pcad,
            0.03,
            0.12,
        )
        .expect("deferred part");
        let feature_count = deferred.document().features.len();
        assert_eq!(feature_count, 8);

        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.cad.dims_m = [0.12, 0.032, 0.09];
        app.workspace.interactive.cad.fillet_r_m = 0.0025;
        app.cad_part = Some(ActiveCadPart::deferred(deferred));

        let encoded = capture(&app)
            .expect("capture")
            .expect("deferred part must capture Some");

        // Force OCCT-absent restore path to verify graceful degradation on every host.
        let prepared = prepare_with_occt(&encoded, false).expect("prepare without OCCT");
        assert!(!prepared.has_live_occt());
        let restored = prepared
            .active_part()
            .expect("restored deferred part")
            .as_deferred()
            .expect("must stay deferred when OCCT disabled");
        assert_eq!(restored.part_id(), "custom_bracket");
        assert_eq!(restored.preset(), Some(OcctBrepPreset::FlangedBracketBrep));
        assert_eq!(restored.document().features.len(), feature_count);
        assert_eq!(restored.pcad_v1(), pcad);
        assert_eq!(restored.tess_lin_deflection_mm(), 0.03);
        assert_eq!(restored.tess_ang_deflection_rad(), 0.12);

        let mut reopened = DesktopStudioApp::new_cpu_preview();
        install(&mut reopened, prepared);
        assert_eq!(
            capture(&reopened).expect("re-capture").as_deref(),
            Some(encoded.as_str())
        );
    }

    #[test]
    fn live_occt_session_roundtrips_with_edited_dimensions_when_available() {
        if !is_occt_available() {
            // Still verify `prepare` accepts a valid PCAD_V1 payload gracefully without OCCT.
            let pcad = sample_pcad_v1();
            let deferred = DeferredCadPart::from_pcad_str(
                "flanged_bracket_brep",
                Some(OcctBrepPreset::FlangedBracketBrep),
                &pcad,
                DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
                DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
            )
            .expect("deferred part");
            let encoded = encode_cad_part(
                &CadStudioState::default(),
                Some(&ActiveCadPart::deferred(deferred)),
            )
            .expect("encode");
            let prepared = prepare(&encoded).expect("prepare without OCCT");
            assert!(!prepared.has_live_occt());
            assert_eq!(prepared.active_part().unwrap().document().features.len(), 8);
            return;
        }

        let mut ws =
            CadWorkspace::flanged_bracket("flanged_bracket_brep", FlangedBracketParams::default())
                .expect("live OCCT flanged bracket");
        ws.edit_dimension(FLANGE_SKETCH_ID, "flange_w", 135.0)
            .expect("edit flange_w");
        ws.set_tessellation_deflection(0.025, 0.12)
            .expect("set tessellation deflection");

        let orig_mass = ws.mass_properties().expect("orig mass_properties");
        let orig_counts = ws.counts().expect("orig counts");
        let orig_pcad = ws.save_pcad_string().expect("orig PCAD_V1");

        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace.interactive.cad.solid_kind_idx = 1;
        app.workspace.interactive.cad.dims_m = [0.135, 0.030, 0.080];
        app.workspace.interactive.cad.fillet_r_m = 0.0025;
        app.cad_part = Some(ActiveCadPart::live(ws));

        let encoded = capture(&app)
            .expect("capture")
            .expect("live OCCT part must capture Some");
        let prepared = prepare(&encoded).expect("prepare live OCCT");
        assert!(prepared.has_live_occt());

        let mut reopened = DesktopStudioApp::new_cpu_preview();
        install(&mut reopened, prepared);

        let restored_ws = reopened
            .cad_part
            .as_ref()
            .and_then(ActiveCadPart::as_live)
            .expect("live CadWorkspace restored");
        assert_eq!(restored_ws.part_id(), "flanged_bracket_brep");
        assert_eq!(
            restored_ws.preset(),
            Some(OcctBrepPreset::FlangedBracketBrep)
        );
        assert_eq!(restored_ws.tess_lin_deflection_mm(), 0.025);
        assert_eq!(restored_ws.tess_ang_deflection_rad(), 0.12);
        assert_eq!(
            restored_ws.save_pcad_string().expect("reopened PCAD_V1"),
            orig_pcad
        );

        let restored_mass = restored_ws.mass_properties().expect("restored mass");
        let restored_counts = restored_ws.counts().expect("restored counts");
        assert!((restored_mass.volume_mm3 - orig_mass.volume_mm3).abs() < 1e-4);
        assert_eq!(restored_counts, orig_counts);

        let step = restored_ws.export_step_ap214().expect("STEP AP214 export");
        assert!(
            step.step_text
                .contains("MANIFOLD_SOLID_BREP('flanged_bracket_brep'")
        );
    }

    #[test]
    fn rejects_corrupt_truncated_nan_invalid_index_and_oversized_payloads() {
        let base_cad = CadStudioState {
            solid_kind_idx: 1,
            dims_m: [0.25, 0.125, 0.0625],
            fillet_r_m: 0.015625,
            ..CadStudioState::default()
        };
        let valid = encode_cad_part(&base_cad, None).expect("encode valid");
        assert!(prepare(&valid).is_ok());

        // Empty, malformed, truncated, trailing junk, duplicate keys.
        assert!(prepare("").is_err());
        assert!(prepare("not json at all").is_err());
        assert!(prepare(&valid[..valid.len() / 2]).is_err());
        assert!(prepare(&format!("{valid} trailing")).is_err());
        assert!(
            prepare(r#"{"format":"broadsword.cad_part","format":"broadsword.cad_part"}"#).is_err()
        );

        let must_reject = |label: &str, mutated: String| {
            assert_ne!(
                mutated, valid,
                "test mutation `{label}` must change payload"
            );
            assert!(
                prepare(&mutated).is_err(),
                "test case `{label}` must fail closed"
            );
        };

        // Unknown format or version, extra/missing fields.
        must_reject(
            "unknown_format",
            valid.replace(FORMAT_TAG, "broadsword.other"),
        );
        must_reject("version_2", valid.replace("\"version\":1", "\"version\":2"));
        must_reject("version_0", valid.replace("\"version\":1", "\"version\":0"));
        must_reject(
            "extra_root_field",
            valid.replace("\"version\":1", "\"version\":1,\"extra\":true"),
        );

        // Invalid solid_kind_idx (out of bounds, negative, float).
        must_reject(
            "solid_kind_oob",
            valid.replace("\"solid_kind_idx\":1", "\"solid_kind_idx\":3"),
        );
        must_reject(
            "solid_kind_neg",
            valid.replace("\"solid_kind_idx\":1", "\"solid_kind_idx\":-1"),
        );
        must_reject(
            "solid_kind_float",
            valid.replace("\"solid_kind_idx\":1", "\"solid_kind_idx\":1.5"),
        );

        // NaN/Inf/zero/negative/out-of-range dimensions and wrong array length.
        must_reject("dim_nan", valid.replace("0.25", "NaN"));
        must_reject("dim_inf", valid.replace("0.25", "Infinity"));
        must_reject("dim_zero", valid.replace("0.25", "0.0"));
        must_reject("dim_neg", valid.replace("0.25", "-0.25"));
        must_reject("dim_too_large", valid.replace("0.25", "100.0"));
        must_reject("dim_too_small", valid.replace("0.25", "0.00001"));
        must_reject(
            "dim_wrong_len",
            valid.replace("[0.25,0.125,0.0625]", "[0.25,0.125]"),
        );

        // Invalid fillet radius (negative or larger than min_dim * 0.49).
        must_reject("fillet_neg", valid.replace("0.015625", "-0.001"));
        must_reject("fillet_too_large", valid.replace("0.015625", "0.05"));

        // Invalid metric counters.
        must_reject(
            "metric_neg",
            valid.replace("\"last_step_bytes\":0", "\"last_step_bytes\":-1"),
        );
        must_reject(
            "metric_huge",
            valid.replace("\"last_tri_count\":0", "\"last_tri_count\":999999999999"),
        );

        // Oversized payload.
        let oversized = " ".repeat(MAX_PAYLOAD_BYTES + 1);
        assert!(prepare(&oversized).is_err());
    }

    #[test]
    fn rejects_corrupt_pcad_v1_even_when_occt_is_absent() {
        let pcad = sample_pcad_v1();
        let deferred = DeferredCadPart::from_pcad_str(
            "custom_part_name",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &pcad,
            DEFAULT_CAD_TESS_LIN_DEFLECTION_MM,
            DEFAULT_CAD_TESS_ANG_DEFLECTION_RAD,
        )
        .expect("deferred part");
        let valid = encode_cad_part(
            &CadStudioState::default(),
            Some(&ActiveCadPart::deferred(deferred)),
        )
        .expect("encode with occt_part");

        // Corrupt PCAD magic, truncated PCAD, NaN dimension in PCAD, unknown preset, bad deflection.
        let cases: [(&str, String); 8] = [
            ("bad_pcad_magic", valid.replace("PCAD_V1", "PCAD_V99")),
            ("truncated_pcad", valid.replace("END_PCAD_V1\\n", "")),
            ("nan_in_pcad", valid.replace("value_mm=120", "value_mm=NaN")),
            (
                "unknown_preset",
                valid.replace(
                    "\"preset\":\"flanged_bracket_brep\"",
                    "\"preset\":\"no_such_preset\"",
                ),
            ),
            (
                "zero_lin_deflection",
                valid.replace(
                    "\"tess_lin_deflection_mm\":0.02",
                    "\"tess_lin_deflection_mm\":0.0",
                ),
            ),
            (
                "neg_ang_deflection",
                valid.replace(
                    "\"tess_ang_deflection_rad\":0.1",
                    "\"tess_ang_deflection_rad\":-0.1",
                ),
            ),
            (
                "empty_part_id",
                valid.replace("\"part_id\":\"custom_part_name\"", "\"part_id\":\"\""),
            ),
            (
                "extra_occt_field",
                valid.replace(
                    "\"part_id\":\"custom_part_name\"",
                    "\"part_id\":\"custom_part_name\",\"bogus\":1",
                ),
            ),
        ];

        for (label, bad) in &cases {
            assert_ne!(bad, &valid, "test mutation `{label}` must change payload");
            assert!(
                prepare_with_occt(bad, false).is_err(),
                "corrupt case `{label}` must fail closed when OCCT is absent"
            );
            assert!(
                prepare(bad).is_err(),
                "corrupt case `{label}` must fail closed in prepare()"
            );
        }
    }

    #[test]
    fn state_digest_tracks_authored_fields_without_serialization() {
        let base_app = DesktopStudioApp::new_cpu_preview();
        let base = state_digest(&base_app).expect("base digest");

        // Workspace fields.
        let mut mutated = DesktopStudioApp::new_cpu_preview();
        mutated.workspace.interactive.cad.solid_kind_idx = 1;
        assert_ne!(state_digest(&mutated).expect("solid_kind"), base);

        let mut mutated = DesktopStudioApp::new_cpu_preview();
        mutated.workspace.interactive.cad.dims_m[0] += 0.01;
        assert_ne!(state_digest(&mutated).expect("dims_m"), base);

        let mut mutated = DesktopStudioApp::new_cpu_preview();
        mutated.workspace.interactive.cad.fillet_r_m += 0.001;
        assert_ne!(state_digest(&mutated).expect("fillet_r_m"), base);

        let mut mutated = DesktopStudioApp::new_cpu_preview();
        mutated.workspace.interactive.cad.last_step_bytes = 512;
        assert_ne!(state_digest(&mutated).expect("last_step_bytes"), base);

        // Parametric part metadata, geometry/dimensions, suppression, and history.
        let cfg = ParametricConfig::default_config().expect("default config");
        let pcad = sample_pcad_v1();
        let part_base = DeferredCadPart::from_pcad_str(
            "part_a",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &pcad,
            0.02,
            0.10,
        )
        .expect("part_base");
        let mut app_with_part = DesktopStudioApp::new_cpu_preview();
        app_with_part.cad_part = Some(ActiveCadPart::deferred(part_base));
        let part_digest = state_digest(&app_with_part).expect("part digest");
        assert_ne!(part_digest, base);

        // Different part_id.
        let part_id_changed = DeferredCadPart::from_pcad_str(
            "part_b",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &pcad,
            0.02,
            0.10,
        )
        .expect("part_id_changed");
        app_with_part.cad_part = Some(ActiveCadPart::deferred(part_id_changed));
        assert_ne!(state_digest(&app_with_part).expect("part_id"), part_digest);

        // Different preset.
        let part_preset_changed = DeferredCadPart::from_pcad_str(
            "part_a",
            Some(OcctBrepPreset::BossFlangedPlate),
            &pcad,
            0.02,
            0.10,
        )
        .expect("part_preset_changed");
        app_with_part.cad_part = Some(ActiveCadPart::deferred(part_preset_changed));
        assert_ne!(state_digest(&app_with_part).expect("preset"), part_digest);

        // Different deflection.
        let part_deflect_changed = DeferredCadPart::from_pcad_str(
            "part_a",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &pcad,
            0.03,
            0.10,
        )
        .expect("part_deflect_changed");
        app_with_part.cad_part = Some(ActiveCadPart::deferred(part_deflect_changed));
        assert_ne!(
            state_digest(&app_with_part).expect("deflection"),
            part_digest
        );

        // Different parametric dimension inside PCAD_V1 document.
        let edited_doc = build_flanged_bracket_document(FlangedBracketParams {
            flange_width_mm: 125.0,
            flange_depth_mm: 90.0,
            flange_thickness_mm: 14.0,
            ..FlangedBracketParams::default()
        })
        .expect("edited doc");
        let edited_pcad = encode_document(&edited_doc, &CommandHistory::new(), &cfg)
            .expect("encode edited doc");
        let part_dim_changed = DeferredCadPart::from_pcad_str(
            "part_a",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &edited_pcad,
            0.02,
            0.10,
        )
        .expect("part_dim_changed");
        app_with_part.cad_part = Some(ActiveCadPart::deferred(part_dim_changed));
        assert_ne!(
            state_digest(&app_with_part).expect("dimension"),
            part_digest
        );

        // Different suppression set.
        let mut suppressed_doc = build_flanged_bracket_document(FlangedBracketParams {
            flange_width_mm: 120.0,
            flange_depth_mm: 90.0,
            flange_thickness_mm: 14.0,
            ..FlangedBracketParams::default()
        })
        .expect("suppressed doc");
        suppressed_doc.suppressed.insert(FeatureId(8));
        let suppressed_pcad = encode_document(&suppressed_doc, &CommandHistory::new(), &cfg)
            .expect("encode suppressed doc");
        let part_suppressed = DeferredCadPart::from_pcad_str(
            "part_a",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &suppressed_pcad,
            0.02,
            0.10,
        )
        .expect("part_suppressed");
        app_with_part.cad_part = Some(ActiveCadPart::deferred(part_suppressed));
        assert_ne!(
            state_digest(&app_with_part).expect("suppressed"),
            part_digest
        );

        // Different history entry / cursor.
        let mut hist = CommandHistory::new();
        hist.push_committed(
            Command::SetSuppressed {
                feature_id: FeatureId(8),
                suppressed: false,
            },
            &cfg,
        )
        .expect("push history cmd");
        let hist_doc = build_flanged_bracket_document(FlangedBracketParams {
            flange_width_mm: 120.0,
            flange_depth_mm: 90.0,
            flange_thickness_mm: 14.0,
            ..FlangedBracketParams::default()
        })
        .expect("hist doc");
        let hist_pcad = encode_document(&hist_doc, &hist, &cfg).expect("encode hist doc");
        let part_hist = DeferredCadPart::from_pcad_str(
            "part_a",
            Some(OcctBrepPreset::FlangedBracketBrep),
            &hist_pcad,
            0.02,
            0.10,
        )
        .expect("part_hist");
        app_with_part.cad_part = Some(ActiveCadPart::deferred(part_hist));
        assert_ne!(state_digest(&app_with_part).expect("history"), part_digest);
    }
}
