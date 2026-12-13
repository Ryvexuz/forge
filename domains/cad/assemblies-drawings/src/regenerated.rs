//! Drawings driven by the cap faces of regenerated rectangular extrusions.
//! Reject other solids rather than projecting a bounding box in their place.

use crate::{
    AsmError, Assembly, DrawingSheet, LocalDatum, Mate, MateId, MateKind, PartId, PartShape,
    RigidPart, Se3, SolvedAssembly, SolverOptions, ViewKind, export_dxf_r12,
    generate_orthographic_drawing, solve_assembly,
};
use brep_kernel::brep::{CurveGeom, SurfaceGeom, TopoRole};
use parametric_cad::{
    features::resolve_semantic_face,
    model::{FeatureId, FeatureKind, PartDocument, SemanticRef},
    transaction::PartSession,
};
use std::collections::BTreeMap;

pub struct ExtrusionPart<'a> {
    pub id: PartId,
    pub name: &'a str,
    pub session: &'a PartSession,
    pub feature: FeatureId,
    pub grounded: bool,
    pub initial_pose: Se3,
}

/// Align the end cap of one part with the start cap of the next.
/// A positive offset places a gap along the first part's local +Z axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapMate {
    pub id: MateId,
    pub from: PartId,
    pub to: PartId,
    pub gap_mm: f64,
}

fn invalid(detail: impl Into<String>) -> AsmError {
    AsmError::InvalidInput {
        context: "regenerated drawing".into(),
        detail: detail.into(),
    }
}

impl ExtrusionPart<'_> {
    fn geometry(&self) -> Result<(RigidPart, [LocalDatum; 2]), AsmError> {
        let doc = self.session.document();
        let solid = self
            .session
            .final_solid()
            .ok_or_else(|| invalid("missing final solid"))?;
        if !matches!(
            doc.feature(self.feature).map(|node| &node.kind),
            Some(FeatureKind::Extrude(_))
        ) || solid.vertices().len() != 8
            || solid.faces().len() != 6
            || solid.edges().len() != 12
            || !solid
                .edges()
                .iter()
                .all(|e| matches!(e.curve, CurveGeom::Line { .. }))
            || !solid
                .faces()
                .iter()
                .all(|f| f.inner_loops.is_empty() && matches!(f.surface, SurfaceGeom::Plane { .. }))
        {
            return Err(invalid("expected a rectangular extrusion"));
        }
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for vertex in solid.vertices() {
            for i in 0..3 {
                min[i] = min[i].min(vertex.point[i]);
                max[i] = max[i].max(vertex.point[i]);
            }
        }
        let shape = PartShape::Box { min, max };
        shape.validate()?;
        // Re-solving a sketch can leave nominally aligned vertices a few ulps
        // apart. Keep the eight corner neighborhoods disjoint even on thin parts.
        let cfg = self.session.config();
        let tol = (0..3)
            .map(|i| (max[i] - min[i]) * 0.25)
            .fold(cfg.sketch_residual_tol.min(cfg.length_tol_mm), f64::min);
        for x in [min[0], max[0]] {
            for y in [min[1], max[1]] {
                for z in [min[2], max[2]] {
                    if !solid.vertices().iter().any(|v| {
                        (v.point[0] - x).abs() <= tol
                            && (v.point[1] - y).abs() <= tol
                            && (v.point[2] - z).abs() <= tol
                    }) {
                        return Err(invalid("expected all eight axis-aligned corners"));
                    }
                }
            }
        }
        let cap = |role, z: f64| {
            let reference = SemanticRef::FaceByProvenance {
                owner_feature: self.feature,
                role,
                local_id: 0,
            };
            let handle = resolve_semantic_face(solid, &reference, self.feature)
                .map_err(|e| invalid(e.to_string()))?;
            let face = solid.face(handle).map_err(|e| invalid(e.to_string()))?;
            let SurfaceGeom::Plane { origin, normal, .. } = face.surface else {
                return Err(invalid("missing planar cap"));
            };
            if (origin[2] - z).abs() > tol || normal[2].abs() != 1.0 {
                return Err(invalid("expected extrusion along positive Z"));
            }
            LocalDatum::with_ref(
                [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5, z],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0],
            )
        };
        let datums = [
            cap(TopoRole::CapStart, min[2])?,
            cap(TopoRole::CapEnd, max[2])?,
        ];
        Ok((
            RigidPart {
                id: self.id,
                name: self.name.into(),
                grounded: self.grounded,
                initial_pose: self.initial_pose,
                shape,
            },
            datums,
        ))
    }
}

#[derive(PartialEq)]
struct Source {
    assembly: Assembly,
    documents: BTreeMap<PartId, (FeatureId, PartDocument)>,
}

impl Source {
    fn bind(parts: &[ExtrusionPart<'_>], mates: &[CapMate]) -> Result<Self, AsmError> {
        let mut documents = BTreeMap::new();
        let mut caps = BTreeMap::new();
        let mut assembly = Assembly::new();
        for part in parts {
            let (rigid, datums) = part.geometry()?;
            assembly.add_part(rigid)?;
            caps.insert(part.id, datums);
            documents.insert(part.id, (part.feature, part.session.document().clone()));
        }
        for m in mates {
            let a = caps
                .get(&m.from)
                .ok_or_else(|| invalid("missing end cap part"))?;
            let b = caps
                .get(&m.to)
                .ok_or_else(|| invalid("missing start cap part"))?;
            assembly.add_mate(Mate {
                id: m.id,
                part_a: m.from,
                part_b: m.to,
                kind: MateKind::Slider {
                    datum_a: a[1],
                    datum_b: b[0],
                    offset_mm: Some(m.gap_mm),
                },
            })?;
        }
        Ok(Self {
            assembly,
            documents,
        })
    }
}

/// Immutable solved snapshot. Export requires the current source bindings.
pub struct RegeneratedDrawing {
    source: Source,
    solved: SolvedAssembly,
    sheet: DrawingSheet,
}

impl RegeneratedDrawing {
    pub fn build(
        parts: &[ExtrusionPart<'_>],
        mates: &[CapMate],
        views: &[ViewKind],
        title: &str,
    ) -> Result<Self, AsmError> {
        let source = Source::bind(parts, mates)?;
        let solved = solve_assembly(&source.assembly, &SolverOptions::default())?;
        let sheet = generate_orthographic_drawing(&solved, views, title)?;
        Ok(Self {
            source,
            solved,
            sheet,
        })
    }

    pub fn solved(&self) -> &SolvedAssembly {
        &self.solved
    }
    pub fn sheet(&self) -> &DrawingSheet {
        &self.sheet
    }

    pub fn export_current(
        &self,
        parts: &[ExtrusionPart<'_>],
        mates: &[CapMate],
    ) -> Result<String, AsmError> {
        if self.source != Source::bind(parts, mates)? {
            return Err(invalid("stale drawing source, regenerate before export"));
        }
        export_dxf_r12(&self.sheet)
    }
}
